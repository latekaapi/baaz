//! The Mac's end of the phone companion (spec §5.1): one entity, held in a
//! gpui global, never a field of the root. It carries the relay connection,
//! the pairing in progress, each paired phone's frame keys, and the phone
//! protocol's streams ([`Endpoint`]); the sessions it serves are the app's
//! own — the session list's rows and the live runtimes the window hands it
//! after every resubscribe ([`RemoteBridge::sync_runtimes`]). A phone's
//! command runs through the session's own verbs ([`super::live`]).
//!
//! Holders keyed by session id: `runtimes` (sid → runtime and its
//! subscription), `dirty`, the endpoint's streams, `pushed` (the last
//! look for pushes). The forget path calls [`RemoteBridge::forget`]; a
//! provisional id renamed on open calls [`RemoteBridge::rekey`].
//!
//! Nothing here touches the network in tests or captures: the relay starts
//! only from [`RemoteBridge::connect`], which the window calls with
//! `crate::runtime::remote_relay`'s answer.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::time::Duration;

use aui_protocol::Session;
use baaz_remote::command::{MacView, SessionFacts};
use baaz_remote::endpoint::{op_name, Applied, ConnId, Endpoint, Model};
use baaz_remote::pairing::{Abort, MacPairing, PairMsg};
use baaz_remote::relay::{allow_frame, close_slot_frame, cmd_http_reply_frame, open_slot_frame, pair_frame, RelayMsg};
use baaz_remote::rows::{browse_row, project_row, with_asks};
use baaz_remote::seal::{peek_pair, Dir, FrameKeys};
use baaz_remote::stream::fresh_epoch;
use baaz_remote::wire::*;
use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task};

use super::live;
use super::push;
use super::store::{FrameRefused, RemoteStore};
use super::transport::{Event, LogSink, RelayConfig, Transport};
use crate::session::runtime::{RuntimeEvent, SessionRuntime};
use baaz_core::providers::ProviderId;
use crate::session_list::SessionList;
use crate::sidebar::SessionState;

/// How often the bridge reads the relay thread's events.
const PUMP: Duration = Duration::from_millis(40);
/// Changes to a session are gathered for this long before going out.
const COALESCE: Duration = Duration::from_millis(250);
/// Every subscribed session is looked at whole this often (spec §1.2): a
/// change to a turn far from the tail reaches the phone within it.
const FULL_PASS: Duration = Duration::from_secs(5);

/// The bridge, for whoever needs it (the window's wiring, Settings › Devices).
pub(crate) struct RemoteGlobal(pub Entity<RemoteBridge>);

impl Global for RemoteGlobal {}

/// Whether the relay is reachable, for Settings › Devices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum RelayStatus {
    /// No relay set, or none allowed this run.
    #[default]
    Off,
    Connecting,
    Connected,
    /// Can't reach it; trying again.
    Unreachable,
}

/// The pairing in progress, as Settings › Devices shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PairingShown {
    /// The link the QR code holds, and when it stops working (ms).
    Link { url: String, expires: u64 },
    /// The four emoji to compare.
    Compare([u8; 4]),
    /// Paired with this phone.
    Paired { device: String },
    /// It ended without a pairing.
    Failed,
}

struct Pairing {
    machine: MacPairing,
    slot: String,
    shown: PairingShown,
}

/// One paired phone with an open conversation this run.
struct Phone {
    keys: FrameKeys,
    conn: ConnId,
    /// The sender epoch of the frames sealed to this phone since it was
    /// last seen (unix ms ‖ 16 random bits): new on each reconnect, as its
    /// counter starts again, so the phone never takes one for a replay.
    epoch: u64,
    ctr: u64,
}

/// A remote action the Mac shows (a toast) and logs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteAction {
    /// The op's name (`decide`, `send`, …).
    pub op: &'static str,
    /// The phone's name, as paired.
    pub device: String,
}

type ActionHook = Rc<dyn Fn(RemoteAction, &mut App)>;

/// What Settings › Devices draws from the bridge.
#[derive(Clone, Debug, PartialEq)]
struct Shown {
    status: RelayStatus,
    pairing: Option<PairingShown>,
    file: super::store::RemoteFile,
    form: u64,
    /// The link's seconds left: the countdown moves once a second.
    seconds_left: Option<u64>,
}

/// A phone's command that needs a session the window opens in the
/// background, never in front: the window does it, then calls
/// [`RemoteBridge::landed`] with the session id (or that it did not open).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OpenWork {
    /// Resume a session no runtime holds, then send it `text`.
    Resume { cmd_id: String, sid: String, text: String },
    /// Start a session in a project's folder, then send it `prompt`.
    New { cmd_id: String, project_id: String, folder: std::path::PathBuf, provider: String, model: Option<String>, prompt: String, effort: Option<String>, mode: Option<String> },
    /// Rename, archive, bring back or move a session, by the window's own
    /// verbs: [`RemoteBridge::managed`] answers.
    Manage { cmd_id: String, op: Op },
}

impl OpenWork {
    pub(crate) fn cmd_id(&self) -> &str {
        match self {
            Self::Resume { cmd_id, .. } | Self::New { cmd_id, .. } | Self::Manage { cmd_id, .. } => cmd_id,
        }
    }
}

type OpenHook = Rc<dyn Fn(OpenWork, &mut App)>;

pub(crate) struct RemoteBridge {
    store: RemoteStore,
    /// Where the bridge's lines go: the app's log, or a test's list. A line
    /// names an op and a pairing id, never content, a key or a token.
    log: LogSink,
    /// `remote.json` as last read: what Settings › Devices draws (never a
    /// file read per frame).
    file: super::store::RemoteFile,
    transport: Option<Transport>,
    pump: Option<Task<()>>,
    status: RelayStatus,
    endpoint: Endpoint,
    phones: HashMap<String, Phone>,
    next_conn: ConnId,
    pairing: Option<Pairing>,
    list: Option<(Entity<SessionList>, Subscription)>,
    runtimes: HashMap<String, (Entity<SessionRuntime>, Subscription)>,
    /// Sessions no runtime holds that a phone opened: the kept turns it
    /// was served, read by range from the transcript store, read-only.
    stored: Kept,
    projects: Vec<(Project, std::path::PathBuf)>,
    providers: Vec<ProviderInfo>,
    dirty: BTreeSet<String>,
    list_dirty: bool,
    pushed: HashMap<String, SessionState>,
    /// Frames for the relay not yet handed to the transport (and, with no
    /// transport, what tests read).
    outbox: Vec<String>,
    on_action: Option<ActionHook>,
    /// Ops waiting on a background open, by command: said once it opened.
    opening: HashMap<String, (&'static str, String)>,
    on_open: Option<OpenHook>,
    flush: Option<Task<()>>,
    /// When the last full pass ran.
    full_at: std::time::Instant,
    /// Tries the relay again each time the Mac wakes.
    woke: Option<Task<()>>,
    /// Settings › Devices' own fields: the relay form, an armed Remove.
    pub(crate) form: crate::remote::devices::DevicesForm,
    /// What the page last drew from, so it redraws only when that moved.
    published: Option<Shown>,
    /// The countdown's once-a-second look while a link shows.
    tick: Option<Task<()>>,
    /// A pairing a capture shows, with no slot behind it (probe builds).
    #[cfg(feature = "probe")]
    captured: Option<PairingShown>,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl RemoteBridge {
    pub(crate) fn new(store: RemoteStore) -> Self {
        Self {
            log: app_log(),
            file: store.file(),
            store,
            transport: None,
            pump: None,
            status: RelayStatus::Off,
            endpoint: Endpoint::new(fresh_epoch()),
            phones: HashMap::new(),
            next_conn: 1,
            pairing: None,
            list: None,
            runtimes: HashMap::new(),
            stored: Kept::default(),
            projects: Vec::new(),
            providers: Vec::new(),
            dirty: BTreeSet::new(),
            list_dirty: false,
            pushed: HashMap::new(),
            outbox: Vec::new(),
            on_action: None,
            opening: HashMap::new(),
            on_open: None,
            flush: None,
            full_at: std::time::Instant::now(),
            woke: None,
            form: Default::default(),
            published: None,
            tick: None,
            #[cfg(feature = "probe")]
            captured: None,
        }
    }

    /// Send the bridge's lines (and its relay thread's) to `log` instead.
    #[cfg(test)]
    pub(crate) fn with_log(mut self, log: LogSink) -> Self {
        self.log = log;
        self
    }

    fn say(&self, line: &str) {
        (self.log)(line);
    }

    /// The bridge of this app, when one was installed.
    pub(crate) fn global(cx: &App) -> Option<Entity<RemoteBridge>> {
        cx.try_global::<RemoteGlobal>().map(|g| g.0.clone())
    }

    /// The bridge of this app, made on first use over this run's state
    /// folder. Made is not connected: see [`Self::connect`].
    pub(crate) fn ensure(cx: &mut App) -> Entity<RemoteBridge> {
        if let Some(bridge) = Self::global(cx) {
            return bridge;
        }
        let store = RemoteStore::new(super::store::secrets(), &crate::store::support_dir());
        let bridge = cx.new(|cx| {
            let mut bridge = RemoteBridge::new(store);
            let mut woke = crate::watchdog::wake_channel();
            bridge.woke = Some(cx.spawn(async move |this, cx| {
                use futures::StreamExt as _;
                while woke.next().await.is_some() {
                    if this.update(cx, |bridge: &mut RemoteBridge, _| bridge.wake()).is_err() {
                        return;
                    }
                }
            }));
            bridge
        });
        cx.set_global(RemoteGlobal(bridge.clone()));
        bridge
    }

    #[cfg(test)]
    pub(crate) fn store(&self) -> &RemoteStore {
        &self.store
    }

    /// `remote.json` as last read.
    pub(crate) fn file(&self) -> &super::store::RemoteFile {
        &self.file
    }

    /// Read `remote.json` again after a write.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let file = self.store.file();
        self.file = file;
        self.publish(cx);
    }

    /// Keep the relay's address, the phone app's and (when typed) the
    /// enrollment secret, then connect as this run allows.
    pub(crate) fn set_relay(&mut self, relay: Option<String>, app: Option<String>, enroll: Option<&str>, cx: &mut Context<Self>) -> Result<(), String> {
        self.store.set_relay(relay.clone(), enroll)?;
        self.store.set_app_url(app)?;
        self.reload(cx);
        self.connect(crate::runtime::remote_relay(relay), cx);
        Ok(())
    }

    /// The one redraw of what Settings › Devices shows: when the relay's
    /// state, the pairing, `remote.json`, the page's form or a link's
    /// countdown moved since the last one. A link past its time ends here.
    fn publish(&mut self, cx: &mut Context<Self>) {
        let now = crate::remote::devices::page_now();
        if let Some(PairingShown::Link { expires, .. }) = self.pairing() {
            if *expires <= now && !crate::runtime::captures() {
                self.expire_link();
            }
        }
        let seconds_left = match self.pairing() {
            Some(PairingShown::Link { expires, .. }) => Some(expires.saturating_sub(now) / 1000),
            _ => None,
        };
        let shown = Shown { status: self.status.clone(), pairing: self.pairing().cloned(), file: self.file.clone(), form: self.form.epoch, seconds_left };
        if self.published.as_ref() != Some(&shown) {
            self.published = Some(shown);
            cx.notify();
        }
    }

    /// A link past its time: the slot shuts and the page says pairing stopped.
    fn expire_link(&mut self) {
        if let Some(pairing) = self.pairing.as_mut() {
            pairing.shown = PairingShown::Failed;
            self.outbox.push(close_slot_frame());
            self.send_outbox();
        }
    }

    /// Change the page's own fields (the relay form, an armed Remove).
    pub(crate) fn edit_form(&mut self, change: impl FnOnce(&mut crate::remote::devices::DevicesForm), cx: &mut Context<Self>) {
        change(&mut self.form);
        self.form.epoch += 1;
        self.publish(cx);
    }

    /// While a link shows, look once a second: its countdown, its end.
    fn tick_while_linked(&mut self, cx: &mut Context<Self>) {
        if self.tick.is_some() || crate::runtime::captures() {
            return;
        }
        self.tick = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
            let linked = this
                .update(cx, |this: &mut RemoteBridge, cx| {
                    this.publish(cx);
                    let linked = matches!(this.pairing(), Some(PairingShown::Link { .. }));
                    if !linked {
                        this.tick = None;
                    }
                    linked
                })
                .unwrap_or(false);
            if !linked {
                return;
            }
        }));
    }

    /// Pushes to this phone stop, or start again.
    pub(crate) fn set_muted(&mut self, pair_id: &str, muted: bool, cx: &mut Context<Self>) {
        if let Err(error) = self.store.set_muted(pair_id, muted) {
            self.say(&format!("mute not kept: {error}"));
        }
        self.reload(cx);
    }

    /// Pushes name neither the session nor the command, or they do again.
    pub(crate) fn set_hide_details(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Err(error) = self.store.set_hide_details(on) {
            self.say(&format!("hide details not kept: {error}"));
        }
        self.reload(cx);
    }

    /// Keep this Mac awake while sessions run (for the phone), or not.
    pub(crate) fn set_keep_awake(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Err(error) = self.store.set_keep_awake(on) {
            self.say(&format!("keep-awake not kept: {error}"));
        }
        self.reload(cx);
    }

    /// The phone app's origin a pairing link opens: the one set, else the
    /// relay's host over https.
    pub(crate) fn app_origin(&self) -> Option<String> {
        if let Some(app) = self.file.app_url.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            return Some(app.trim_end_matches('/').to_owned());
        }
        let relay = self.file.relay_url.as_deref()?;
        let host = relay.strip_prefix("wss://").or_else(|| relay.strip_prefix("ws://"))?;
        Some(format!("https://{}", host.split('/').next()?))
    }

    pub(crate) fn status(&self) -> &RelayStatus {
        &self.status
    }

    pub(crate) fn pairing(&self) -> Option<&PairingShown> {
        #[cfg(feature = "probe")]
        if let Some(shown) = &self.captured {
            return Some(shown);
        }
        self.pairing.as_ref().map(|p| &p.shown)
    }

    /// Show `shown` as the pairing, for a capture (probe builds).
    #[cfg(feature = "probe")]
    pub(crate) fn show_for_capture(&mut self, shown: PairingShown, cx: &mut Context<Self>) {
        self.captured = Some(shown);
        self.publish(cx);
    }

    /// Show `pairs` as paired phones, for a capture (probe builds).
    #[cfg(feature = "probe")]
    pub(crate) fn add_capture_phones(&mut self, pairs: &[super::store::PairMeta], cx: &mut Context<Self>) -> Result<(), String> {
        self.store.add_capture_pairs(pairs)?;
        self.reload(cx);
        Ok(())
    }

    /// Who the Mac tells about each remote action (the window's toast).
    pub(crate) fn set_on_open(&mut self, hook: impl Fn(OpenWork, &mut App) + 'static) {
        self.on_open = Some(Rc::new(hook));
    }

    pub(crate) fn set_on_action(&mut self, hook: impl Fn(RemoteAction, &mut App) + 'static) {
        self.on_action = Some(Rc::new(hook));
    }

    /// The projects a phone may start a session in, with their folders, and
    /// the providers it may start one on.
    pub(crate) fn set_catalog(&mut self, projects: Vec<(Project, std::path::PathBuf)>, providers: Vec<ProviderInfo>, cx: &mut Context<Self>) {
        if self.projects != projects || self.providers != providers {
            self.projects = projects;
            self.providers = providers;
            self.list_dirty = true;
            self.schedule_flush(cx);
        }
    }

    /// A session no runtime holds, read from the transcript store so a
    /// phone can read it (spec §1.1): its newest page, whatever the phone
    /// asks; older pages come as it scrolls ([`Self::extend_stored`]).
    /// Nothing kept, or a row the person cannot browse to: the phone hears
    /// the session is gone. At most [`KEPT_HELD`] are held; the one read
    /// longest ago goes first.
    fn load_stored(&mut self, sid: &str, cx: &mut Context<Self>) {
        if self.runtimes.contains_key(sid) {
            return;
        }
        self.stored.tick += 1;
        if let Some(kept) = self.stored.sessions.get_mut(sid) {
            kept.read_at = self.stored.tick;
            return;
        }
        let Some((list, _)) = &self.list else { return };
        let list = list.read(cx);
        if !list.sessions.iter().any(|e| e.id == sid && baaz_remote::rows::browse_row(e).is_some()) {
            return;
        }
        let Some((provider, session_id, workspace, kind)) = kept_key(list, sid, &self.stored.muse) else { return };
        let read = baaz_core::transcripts::with_store(&baaz_core::store::support_dir(), |conn| baaz_core::transcripts::read_range(conn, &provider, &session_id, None, PAGE_TURNS as usize));
        let Ok(Ok(Some((first, turns, _)))) = read else { return };
        let mut session = Session::new(sid, baaz_core::handoff::wire_provider(kind), "", &workspace);
        session.turns = turns;
        while self.stored.sessions.len() >= KEPT_HELD {
            let Some(oldest) = self.stored.sessions.iter().min_by_key(|(_, k)| k.read_at).map(|(id, _)| id.clone()) else { break };
            self.stored.sessions.remove(&oldest);
        }
        self.stored.sessions.insert(sid.to_owned(), KeptSession { session, first: first as u32, provider, session_id, read_at: self.stored.tick });
    }

    /// Before a diff of a kept session: all its turns, since a diff is of
    /// the whole session or of a turn the phone may hold and the Mac not.
    /// The read stays on the Mac; the reply is bounded.
    fn whole_stored(&mut self, sid: &str, cx: &mut Context<Self>) {
        self.load_stored(sid, cx);
        let Some(kept) = self.stored.sessions.get(sid) else { return };
        let before = kept.first;
        if before > 0 {
            self.read_before(sid, before, before);
        }
    }

    /// Before an older page of a kept session: read the turns it needs
    /// that are not held yet, and only those.
    fn extend_stored(&mut self, older: &Older, cx: &mut Context<Self>) {
        self.load_stored(&older.sid, cx);
        self.read_before(&older.sid, older.before, older.limit.clamp(1, PAGE_TURNS));
    }

    /// Hold a kept session's turns from `before − limit` on, reading only
    /// those not held yet.
    fn read_before(&mut self, sid: &str, before: u32, limit: u32) {
        let Some(kept) = self.stored.sessions.get_mut(sid) else { return };
        let want = before.min(kept.first + kept.session.turns.len() as u32).saturating_sub(limit);
        if want >= kept.first {
            return;
        }
        let (provider, session_id, before) = (kept.provider.clone(), kept.session_id.clone(), kept.first as usize);
        let read = baaz_core::transcripts::with_store(&baaz_core::store::support_dir(), |conn| {
            baaz_core::transcripts::read_range(conn, &provider, &session_id, Some(before), before - want as usize)
        });
        let Ok(Ok(Some((first, mut turns, _)))) = read else { return };
        turns.append(&mut kept.session.turns);
        kept.session.turns = turns;
        kept.first = first as u32;
    }

    /// Which Muse sessions read fresh from the transcript store: one query,
    /// on each list change.
    fn reread_kept_muse(&mut self) {
        let read = baaz_core::transcripts::with_store(&baaz_core::store::support_dir(), |conn| baaz_core::transcripts::kept_sources(conn, "muse"));
        self.stored.muse = read.ok().and_then(Result::ok).unwrap_or_default();
    }

    fn reread_catalog(&mut self, cx: &mut Context<Self>) {
        let Some((list, _)) = &self.list else { return };
        let (projects, providers) = live::catalog(&list.read(cx).projects);
        if self.projects != projects || self.providers != providers {
            self.projects = projects;
            self.providers = providers;
            self.list_dirty = true;
        }
    }

    /// Connect to `url` as this Mac (the window passes what the runtime
    /// seam allows; `None` disconnects).
    pub(crate) fn connect(&mut self, url: Option<String>, cx: &mut Context<Self>) {
        self.transport = None;
        self.pump = None;
        self.status = RelayStatus::Off;
        // A test build never reaches a relay, whatever it was told: with no
        // runtime installed the seam would allow one.
        let Some(url) = url.filter(|_| !cfg!(test)) else { return self.publish(cx) };
        let identity = match self.store.identity() {
            Ok(identity) => identity,
            Err(error) => {
                self.say(&format!("no identity: {error}"));
                return self.publish(cx);
            }
        };
        match Transport::start_logging(RelayConfig::new(url, identity.seed(), self.store.enroll()), self.log.clone()) {
            Ok(transport) => {
                self.transport = Some(transport);
                self.status = RelayStatus::Connecting;
                self.pump = Some(cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(PUMP).await;
                    if this.update(cx, |this, cx| this.pump(cx)).is_err() {
                        return;
                    }
                }));
            }
            Err(error) => self.say(&error),
        }
        self.publish(cx);
    }

    /// Try the relay now (the Mac woke).
    pub(crate) fn wake(&self) {
        if let Some(transport) = &self.transport {
            transport.reconnect();
        }
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        let events = self.transport.as_ref().map(Transport::drain).unwrap_or_default();
        for event in events {
            self.on_event(event, cx);
        }
        if self.full_at.elapsed() >= FULL_PASS {
            self.full_pass(cx);
        }
        self.send_outbox();
    }

    /// Every subscribed session, every turn: what the quick looks missed.
    pub(crate) fn full_pass(&mut self, cx: &mut Context<Self>) {
        self.full_at = std::time::Instant::now();
        let mut out = Vec::new();
        {
            let model = LiveModel::new(cx, self.list.as_ref().map(|(l, _)| l), &self.runtimes, &self.stored, &self.projects, &self.providers);
            for sid in self.endpoint.streamed() {
                out.extend(self.endpoint.changed_with(&model, &sid, true));
            }
        }
        self.deliver(out, None);
    }

    fn send_outbox(&mut self) {
        if let Some(transport) = &self.transport {
            for frame in self.outbox.drain(..) {
                transport.send(frame);
            }
        }
    }

    /// One event from the relay thread.
    pub(crate) fn on_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Online => {
                self.status = RelayStatus::Connected;
                self.upload_allow();
                self.publish(cx);
            }
            Event::Offline { .. } => {
                self.status = RelayStatus::Unreachable;
                for phone in self.phones.drain().map(|(_, p)| p) {
                    self.endpoint.disconnect(phone.conn);
                }
                if self.pairing.as_ref().is_some_and(|p| !matches!(p.shown, PairingShown::Paired { .. })) {
                    self.pairing = Some(Pairing { shown: PairingShown::Failed, ..self.pairing.take().expect("checked") });
                }
                self.publish(cx);
            }
            Event::Frame(msg) => self.on_relay(msg, cx),
        }
    }

    fn on_relay(&mut self, msg: RelayMsg, cx: &mut Context<Self>) {
        match msg {
            RelayMsg::Pair { slot, m } => self.on_pair(&slot, &m, cx),
            RelayMsg::PairClosed { slot } => {
                if self.pairing.as_ref().is_some_and(|p| p.slot == slot && !matches!(p.shown, PairingShown::Paired { .. })) {
                    self.end_pairing(Abort::OutOfOrder, cx);
                }
            }
            RelayMsg::Sealed(frame) => {
                let Some((pair_id, msg)) = self.open_frame(&frame) else { return };
                let conn = self.phones[&pair_id].conn;
                let replies = self.handle(&pair_id, conn, msg, cx);
                self.deliver(replies, None);
            }
            RelayMsg::CmdHttp { req, pair_id, frame } => {
                // A notification action: its reply goes back on the HTTP request.
                // A frame from another phone than the request names is dropped.
                if peek_pair(&frame).as_deref() != Some(pair_id.as_str()) {
                    return;
                }
                let Some((pair_id, msg)) = self.open_frame(&frame) else { return };
                let replies = self.handle(&pair_id, HTTP_CONN, msg, cx);
                self.deliver(replies, Some((&pair_id, &req)));
            }
            RelayMsg::RelayError { code } => self.say(&format!("relay error {code}")),
            // The push service no longer knows the subscription: pushes to it stop.
            RelayMsg::PushResult { id: Some(pair_id), status: 404 | 410, .. } if self.store.drop_push_sub(&pair_id).is_ok() => {
                self.say("push: a phone's subscription is gone; dropped");
            }
            _ => {}
        }
    }

    /// Opens a frame from a paired phone, or `None` for a forged,
    /// misdirected, replayed or unreadable one (dropped). The replay window
    /// is written before the frame is used.
    fn open_frame(&mut self, frame: &str) -> Option<(String, PhoneMsg)> {
        let pair_id = peek_pair(frame)?;
        let key = self.store.pair_key(&pair_id)?;
        let phone = self.phones.entry(pair_id.clone()).or_insert_with(|| {
            let conn = self.next_conn;
            self.next_conn += 1;
            Phone { keys: FrameKeys::derive(&key, &pair_id), conn, epoch: (now() << 16) | (fresh_epoch() & 0xffff), ctr: 0 }
        });
        let (header, plain) = phone.keys.open(Dir::P2m, frame).ok()?;
        match self.store.accept_frame(&pair_id, header.epoch()?, header.c, now()) {
            Ok(()) => {}
            Err(FrameRefused::Replayed(_) | FrameRefused::Unknown | FrameRefused::Unsaved) => return None,
        }
        let msg = serde_json::from_slice::<PhoneMsg>(&plain).ok()?;
        self.file = self.store.file();
        Some((pair_id, msg))
    }

    /// One message from a phone: the Mac's own business first (its push
    /// subscription, its goodbye), the rest to the protocol.
    fn handle(&mut self, pair_id: &str, conn: ConnId, msg: PhoneMsg, cx: &mut Context<Self>) -> Vec<(ConnId, MacMsg)> {
        match &msg {
            PhoneMsg::PushSub(sub) => {
                if let Err(error) = self.store.set_push_sub(pair_id, sub.clone()) {
                    self.say(&format!("push subscription not kept: {error}"));
                }
                return Vec::new();
            }
            PhoneMsg::Bye(_) => {
                self.remove_phone(pair_id, cx);
                return Vec::new();
            }
            PhoneMsg::Hello(hello) => {
                if let Err(error) = self.store.set_build(pair_id, &hello.device.build) {
                    self.say(&format!("build not kept: {error}"));
                }
                self.reload(cx);
            }
            _ => {}
        }
        match &msg {
            PhoneMsg::Subscribe(sub) => self.load_stored(&sub.sid, cx),
            PhoneMsg::Older(older) => self.extend_stored(older, cx),
            // Bounded however often a phone asks: a held session is not
            // read again, and at most KEPT_HELD are held.
            PhoneMsg::Cmd(Cmd { op: Op::DiffFiles { sid, .. } | Op::DiffFile { sid, .. }, .. }) => self.whole_stored(sid, cx),
            _ => {}
        }
        // Reading the diff is not an action: only what acts is said.
        let action = match &msg {
            PhoneMsg::Cmd(cmd) if !matches!(cmd.op, Op::DiffFiles { .. } | Op::DiffFile { .. }) => Some((op_name(&cmd.op), cmd.cmd_id.clone())),
            _ => None,
        };
        self.reread_catalog(cx);
        let applied = self.endpoint.applied.len();
        let (replies, later) = {
            let mut model = LiveModel::new(cx, self.list.as_ref().map(|(l, _)| l), &self.runtimes, &self.stored, &self.projects, &self.providers);
            let replies = self.endpoint.handle(&mut model, conn, msg, now());
            (replies, model.later)
        };
        if let Some((op, cmd_id)) = action.filter(|_| self.endpoint.applied.len() > applied) {
            let done = replies.iter().any(|(_, reply)| matches!(reply, MacMsg::Ack(ack) if ack.ok && ack.cmd_id == cmd_id));
            match later.first() {
                // Done in the background: said once it has happened.
                Some(work) => {
                    self.opening.insert(work.cmd_id().to_owned(), (op, pair_id.to_owned()));
                }
                None if done => self.said_by_phone(op, pair_id, cx),
                None => {}
            }
        }
        for work in later {
            match self.on_open.clone() {
                Some(hook) => hook(work, cx),
                // No window to open it in: refused at once.
                None => self.landed(work.cmd_id(), Err(()), cx),
            }
        }
        replies
    }

    /// The window opened (or could not open) the session an [`OpenWork`]
    /// asked for: the phone hears its id, or that it did not open.
    pub(crate) fn landed(&mut self, cmd_id: &str, sid: Result<String, ()>, cx: &mut Context<Self>) {
        if let Some((op, pair_id)) = self.opening.remove(cmd_id) {
            match sid {
                Ok(_) => self.said_by_phone(op, &pair_id, cx),
                Err(()) => self.say(&format!("{op} from {pair_id} did not open")),
            }
        }
        let out = self.landed_replies(cmd_id, sid, cx);
        self.deliver(out, None);
    }

    /// The window ran a phone's manage op ([`OpenWork::Manage`]): the phone
    /// hears it done, or the Mac's refusal in fixed words.
    pub(crate) fn managed(&mut self, cmd_id: &str, sid: &str, result: Result<(), &'static str>, cx: &mut Context<Self>) {
        if let Some((op, pair_id)) = self.opening.remove(cmd_id) {
            match result {
                Ok(()) => self.said_by_phone(op, &pair_id, cx),
                Err(_) => self.say(&format!("{op} from {pair_id} refused")),
            }
        }
        let (reply, touched) = match result {
            Ok(()) => (MacMsg::Ack(Ack { cmd_id: cmd_id.to_owned(), ok: true, result: None }), Some(sid.to_owned())),
            Err(words) => (MacMsg::Error(WireError { cmd_id: Some(cmd_id.to_owned()), code: ErrorCode::BadRequest, message: words.to_owned() }), None),
        };
        let out = {
            let model = LiveModel::new(cx, self.list.as_ref().map(|(l, _)| l), &self.runtimes, &self.stored, &self.projects, &self.providers);
            self.endpoint.complete(&model, cmd_id, reply, touched)
        };
        self.deliver(out, None);
    }

    /// The Mac shows and logs what a phone did. No content: the op and the
    /// phone, never the words.
    fn said_by_phone(&mut self, op: &'static str, pair_id: &str, cx: &mut Context<Self>) {
        self.say(&format!("{op} from {pair_id}"));
        let device = self.file.pairs.iter().find(|p| p.pair_id == pair_id).map(|p| p.device_name.clone()).unwrap_or_default();
        if let Some(hook) = self.on_action.clone() {
            hook(RemoteAction { op, device }, cx);
        }
    }

    fn landed_replies(&mut self, cmd_id: &str, sid: Result<String, ()>, cx: &mut Context<Self>) -> Vec<(ConnId, MacMsg)> {
        let (reply, touched) = match sid {
            Ok(sid) => (MacMsg::Ack(Ack { cmd_id: cmd_id.to_owned(), ok: true, result: Some(serde_json::json!({ "sid": sid })) }), Some(sid)),
            // Fixed words: why an open failed can name folders and the provider's own messages.
            Err(()) => (
                MacMsg::Error(WireError { cmd_id: Some(cmd_id.to_owned()), code: ErrorCode::Unsupported, message: "The session did not open on the Mac".into() }),
                None,
            ),
        };
        let model = LiveModel::new(cx, self.list.as_ref().map(|(l, _)| l), &self.runtimes, &self.stored, &self.projects, &self.providers);
        self.endpoint.complete(&model, cmd_id, reply, touched)
    }

    /// Seal each reply to its phone; one to [`HTTP_CONN`] answers `http`.
    fn deliver(&mut self, replies: Vec<(ConnId, MacMsg)>, http: Option<(&str, &str)>) {
        let mut answered = false;
        for (to, reply) in replies {
            let Ok(body) = serde_json::to_vec(&reply) else { continue };
            if to == HTTP_CONN {
                let Some((pair_id, req)) = http.filter(|_| !answered) else { continue };
                let Some(phone) = self.phones.get_mut(pair_id) else { continue };
                phone.ctr += 1;
                let frame = phone.keys.seal(Dir::M2p, phone.epoch, phone.ctr, &body);
                self.outbox.push(cmd_http_reply_frame(req, &frame));
                answered = true;
                continue;
            }
            let Some(phone) = self.phones.values_mut().find(|p| p.conn == to) else { continue };
            phone.ctr += 1;
            self.outbox.push(phone.keys.seal(Dir::M2p, phone.epoch, phone.ctr, &body));
        }
        self.send_outbox();
    }

    fn upload_allow(&mut self) {
        let Ok(identity) = self.store.identity() else { return };
        match self.store.next_allow() {
            Ok((version, entries)) => self.outbox.push(allow_frame(&identity, version, &entries)),
            Err(error) => self.say(&format!("allow-list not sent: {error}")),
        }
        self.send_outbox();
    }

    // ------------------------------------------------------------ pairing

    /// Open a pairing slot: the link for the QR code (the phone app at
    /// `origin`). Needs the relay connected.
    pub(crate) fn start_pairing(&mut self, origin: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let relay = self.file.relay_url.clone().ok_or("Set the relay first")?;
        // A slot opens at the relay: while its socket is down the frame
        // would be dropped and the code shown could never work.
        if matches!(self.status, RelayStatus::Connecting | RelayStatus::Unreachable) {
            return Err("Pairing waits for the relay to connect".into());
        }
        let identity = self.store.identity()?;
        let (machine, link) = MacPairing::open(&identity, &relay, now());
        let machine = machine.with_name(&mac_name());
        self.outbox.push(open_slot_frame(&link.s, &link.t, link.e));
        self.pairing = Some(Pairing { machine, slot: link.s.clone(), shown: PairingShown::Link { url: link.to_url(origin), expires: link.e } });
        self.send_outbox();
        self.publish(cx);
        self.tick_while_linked(cx);
        Ok(())
    }

    /// The person compared the emoji.
    pub(crate) fn confirm_pairing(&mut self, matches: bool, cx: &mut Context<Self>) {
        let Some(pairing) = self.pairing.as_mut() else { return };
        if !matches!(pairing.shown, PairingShown::Compare(_)) {
            return;
        }
        match pairing.machine.confirm(matches) {
            Ok(reply) => {
                let slot = pairing.slot.clone();
                if let Some(reply) = reply.and_then(|r| serde_json::to_string(&r).ok()) {
                    self.outbox.push(pair_frame(&slot, &reply));
                }
                self.finish_if_done(cx);
            }
            Err(why) => self.end_pairing(why, cx),
        }
        self.send_outbox();
        self.publish(cx);
    }

    /// Stop the pairing in progress (or clear what it showed).
    pub(crate) fn cancel_pairing(&mut self, cx: &mut Context<Self>) {
        if self.pairing.take().is_some_and(|p| !matches!(p.shown, PairingShown::Paired { .. } | PairingShown::Failed)) {
            self.outbox.push(close_slot_frame());
            self.send_outbox();
        }
        self.publish(cx);
    }

    fn on_pair(&mut self, slot: &str, m: &str, cx: &mut Context<Self>) {
        let Some(pairing) = self.pairing.as_mut().filter(|p| p.slot == slot) else { return };
        let reply = match serde_json::from_str::<PairMsg>(m) {
            Ok(msg) => pairing.machine.receive(msg, now()),
            Err(_) => Err(Abort::OutOfOrder),
        };
        match reply {
            Ok(reply) => {
                if let Some(reply) = reply.and_then(|r| serde_json::to_string(&r).ok()) {
                    self.outbox.push(pair_frame(slot, &reply));
                }
                if let Some(sas) = pairing.machine.sas().filter(|_| matches!(pairing.shown, PairingShown::Link { .. })) {
                    pairing.shown = PairingShown::Compare(sas);
                }
                self.finish_if_done(cx);
            }
            Err(why) => self.end_pairing(why, cx),
        }
        self.send_outbox();
        self.publish(cx);
    }

    fn finish_if_done(&mut self, cx: &mut Context<Self>) {
        let Some(side) = self.pairing.as_ref().and_then(|p| p.machine.finished()).cloned() else { return };
        if let Err(error) = self.store.add_pair(&side, now()) {
            self.say(&format!("pairing not kept: {error}"));
            return self.end_pairing(Abort::OutOfOrder, cx);
        }
        self.say(&format!("paired {}", side.pair_id));
        self.reload(cx);
        self.upload_allow();
        self.outbox.push(close_slot_frame());
        if let Some(pairing) = self.pairing.as_mut() {
            pairing.shown = PairingShown::Paired { device: side.device_name.clone() };
        }
    }

    fn end_pairing(&mut self, why: Abort, cx: &mut Context<Self>) {
        if let Some(pairing) = self.pairing.as_mut() {
            pairing.shown = PairingShown::Failed;
            self.outbox.push(close_slot_frame());
            self.say(&format!("pairing ended: {}", format!("{why:?}").to_lowercase()));
        }
        self.publish(cx);
    }

    /// Forget a phone: it leaves the allow-list at once and its key is gone.
    pub(crate) fn remove_phone(&mut self, pair_id: &str, cx: &mut Context<Self>) {
        if let Err(error) = self.store.remove_pair(pair_id) {
            self.say(&format!("phone not removed: {error}"));
        }
        self.reload(cx);
        if let Some(phone) = self.phones.remove(pair_id) {
            self.endpoint.disconnect(phone.conn);
        }
        self.upload_allow();
        self.publish(cx);
    }

    // ------------------------------------------------------------ sessions

    /// Follow the session list: its rows are the phone's list.
    pub(crate) fn observe_list(&mut self, list: Entity<SessionList>, cx: &mut Context<Self>) {
        let subscription = cx.observe(&list, |this, list, cx| {
            // The projects come with the list; the catalog follows them.
            let (projects, providers) = live::catalog(&list.read(cx).projects);
            this.set_catalog(projects, providers, cx);
            this.list_dirty = true;
            this.schedule_flush(cx);
        });
        let (projects, providers) = live::catalog(&list.read(cx).projects);
        self.set_catalog(projects, providers, cx);
        self.list = Some((list, subscription));
        self.list_dirty = true;
        self.schedule_flush(cx);
    }

    /// The live runtimes now, after the window resubscribed: the bridge
    /// hears each one's changes, once.
    pub(crate) fn sync_runtimes(&mut self, runtimes: &[Entity<SessionRuntime>], cx: &mut Context<Self>) {
        let live: HashMap<String, Entity<SessionRuntime>> = runtimes.iter().map(|rt| (rt.read(cx).session_id.clone(), rt.clone())).collect();
        self.runtimes.retain(|sid, (rt, _)| live.get(sid).is_some_and(|now| now == rt));
        for (sid, runtime) in live {
            if self.runtimes.contains_key(&sid) {
                continue;
            }
            let heard = sid.clone();
            let subscription = cx.subscribe(&runtime, move |this, _, event: &RuntimeEvent, cx| {
                if !matches!(event, RuntimeEvent::MenusStale | RuntimeEvent::RetryDraft { .. }) {
                    this.dirty.insert(heard.clone());
                    this.list_dirty = true;
                    this.schedule_flush(cx);
                }
            });
            // Live now: its kept copy would only go stale.
            self.stored.sessions.remove(&sid);
            self.runtimes.insert(sid.clone(), (runtime, subscription));
            self.dirty.insert(sid);
        }
        self.list_dirty = true;
        self.schedule_flush(cx);
    }

    /// The session is gone from the list: its row leaves the phones.
    pub(crate) fn forget(&mut self, sid: &str) {
        self.runtimes.remove(sid);
        self.stored.sessions.remove(sid);
        self.dirty.remove(sid);
        self.pushed.remove(sid);
        let out = self.endpoint.forget(sid);
        self.deliver(out, None);
    }

    /// A provisional id became `new` when the session opened.
    pub(crate) fn rekey(&mut self, old: &str, new: &str, cx: &mut Context<Self>) {
        self.runtimes.remove(old);
        if let Some(state) = self.pushed.remove(old) {
            self.pushed.insert(new.to_owned(), state);
        }
        let out = {
            let model = LiveModel::new(cx, self.list.as_ref().map(|(l, _)| l), &self.runtimes, &self.stored, &self.projects, &self.providers);
            self.endpoint.rekey(&model, old)
        };
        self.deliver(out, None);
    }

    fn schedule_flush(&mut self, cx: &mut Context<Self>) {
        if self.flush.is_some() {
            return;
        }
        self.flush = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COALESCE).await;
            let _ = this.update(cx, |this, cx| {
                this.flush = None;
                this.flush_now(cx);
            });
        }));
    }

    /// Send what changed since the last flush: rows, each dirty session's
    /// stream, and the pushes those moves call for.
    pub(crate) fn flush_now(&mut self, cx: &mut Context<Self>) {
        self.reread_catalog(cx);
        let dirty: Vec<String> = std::mem::take(&mut self.dirty).into_iter().collect();
        let list_dirty = std::mem::take(&mut self.list_dirty);
        if list_dirty {
            self.reread_kept_muse();
        }
        let mut out = Vec::new();
        {
            let model = LiveModel::new(cx, self.list.as_ref().map(|(l, _)| l), &self.runtimes, &self.stored, &self.projects, &self.providers);
            if list_dirty {
                out.extend(self.endpoint.list_changed(&model));
            }
            for sid in &dirty {
                out.extend(self.endpoint.changed(&model, sid));
            }
        }
        self.deliver(out, None);
        if list_dirty {
            self.push_moves(cx);
        }
    }

    fn push_moves(&mut self, cx: &mut Context<Self>) {
        let Some((list, _)) = &self.list else { return };
        let file = self.file.clone();
        let targets: Vec<push::Target> = file
            .pairs
            .iter()
            .map(|p| push::Target { pair_id: p.pair_id.clone(), muted: p.muted, sub: self.store.push_sub(&p.pair_id) })
            .collect();
        let at_mac = push::person_at_mac(crate::attention::app_is_active(), if cfg!(test) { Duration::ZERO } else { push::idle() });
        let mac_id = self.store.identity().map(|i| i.mac_id()).unwrap_or_default();
        let runtimes = &self.runtimes;
        let ask_of = |sid: &str| runtimes.get(sid).and_then(|(rt, _)| live::facts(rt.read(cx)).asks.into_iter().next());
        let decision = push::decide(&self.pushed, list.read(cx).sessions.iter().filter(|e| baaz_remote::rows::shown(e)), at_mac, file.hide_details, &mac_id, &targets, ask_of);
        self.pushed = decision.states;
        for out in decision.out {
            let Some(sub) = targets.iter().find(|t| t.pair_id == out.pair_id).and_then(|t| t.sub.as_ref()) else { continue };
            if let Some(frame) = push::sealed(&out, sub) {
                self.outbox.push(frame);
            }
        }
        self.send_outbox();
    }

    /// Frames waiting for the relay (tests read what the bridge sent).
    #[cfg(test)]
    pub(crate) fn take_outbox(&mut self) -> Vec<String> {
        std::mem::take(&mut self.outbox)
    }
}

/// The app's log, each line marked as the phone companion's.
fn app_log() -> LogSink {
    std::sync::Arc::new(|line| crate::baaz_log!("remote: {line}"))
}

/// The connection a notification action's reply goes back on.
const HTTP_CONN: ConnId = ConnId::MAX;

/// This Mac's name as the phone shows it: the name in System Settings ›
/// General › Sharing. A test or capture names a fixed one.
fn mac_name() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        if cfg!(test) || crate::runtime::captures() {
            return "Studio Mac".to_owned();
        }
        #[cfg(target_os = "macos")]
        {
            use objc2::{msg_send, runtime::AnyObject};
            // SAFETY: `currentHost` and `localizedName` are plain Foundation
            // queries returning an autoreleased object or nil.
            unsafe {
                let host: *mut AnyObject = msg_send![objc2::class!(NSHost), currentHost];
                if !host.is_null() {
                    let name: *mut objc2_foundation::NSString = msg_send![host, localizedName];
                    if let Some(name) = name.as_ref().map(ToString::to_string).filter(|n| !n.is_empty()) {
                        return name;
                    }
                }
            }
        }
        "Mac".to_owned()
    })
    .clone()
}

/// The app's sessions as the protocol reads them, for one call.
struct LiveModel<'a> {
    cx: &'a mut App,
    mac_name: String,
    list: Option<&'a Entity<SessionList>>,
    runtimes: &'a HashMap<String, (Entity<SessionRuntime>, Subscription)>,
    stored: &'a Kept,
    projects: &'a [(Project, std::path::PathBuf)],
    providers: &'a [ProviderInfo],
    /// Commands the window finishes: [`RemoteBridge::landed`] answers them.
    later: Vec<OpenWork>,
}

impl<'a> LiveModel<'a> {
    fn new(
        cx: &'a mut App,
        list: Option<&'a Entity<SessionList>>,
        runtimes: &'a HashMap<String, (Entity<SessionRuntime>, Subscription)>,
        stored: &'a Kept,
        projects: &'a [(Project, std::path::PathBuf)],
        providers: &'a [ProviderInfo],
    ) -> Self {
        Self { cx, mac_name: mac_name(), list, runtimes, stored, projects, providers, later: Vec::new() }
    }
}

impl LiveModel<'_> {
    fn runtime(&self, sid: &str) -> Option<&SessionRuntime> {
        self.runtimes.get(sid).map(|(rt, _)| rt.read(self.cx))
    }

    fn entry(&self, sid: &str) -> Option<&crate::sidebar::SessionEntry> {
        self.list?.read(self.cx).sessions.iter().find(|e| e.id == sid)
    }
}

impl LiveModel<'_> {
    /// The list's rows that `pick` admits, each told whether it is live
    /// (its asks) or only kept (readable from transcript.db or not).
    fn rows_by(&self, pick: fn(&crate::sidebar::SessionEntry) -> Option<Row>) -> Vec<Row> {
        let Some(list) = self.list else { return Vec::new() };
        let list = list.read(self.cx);
        list.sessions
            .iter()
            .filter_map(|entry| {
                let row = pick(entry)?;
                Some(match self.runtime(&entry.id) {
                    Some(runtime) => with_asks(row, &live::facts(runtime).asks),
                    // Not open: readable only from what transcript.db keeps.
                    None => Row { readable: kept_key(list, &entry.id, &self.stored.muse).is_some(), ..row },
                })
            })
            .collect()
    }
}

/// The kept sessions a phone was served, and which Muse sessions are kept
/// fresh.
#[derive(Default)]
pub(crate) struct Kept {
    sessions: HashMap<String, KeptSession>,
    /// Counts reads, so the one read longest ago is known.
    tick: u64,
    /// Muse session id → the fingerprint its kept copy was written at.
    muse: HashMap<String, String>,
}

/// The most kept sessions the Mac holds read for phones at once; the one
/// read longest ago goes first, and reads again when a phone next asks.
pub(super) const KEPT_HELD: usize = 8;

/// One kept session as far as a phone has read it.
struct KeptSession {
    /// Its turns from `first` to its end.
    session: Session,
    first: u32,
    provider: String,
    session_id: String,
    /// [`Kept::tick`] when a phone last read it.
    read_at: u64,
}

/// Where the transcript store keeps a session no runtime holds: a
/// provider-lane session through its record; a Muse session under its own
/// id, only while the kept copy is as fresh as Muse's index says (a stale
/// one would show a conversation that has moved on). `None`: the Mac cannot
/// read it without running Muse, and the phone says to open it on the Mac.
fn kept_key(list: &SessionList, sid: &str, muse: &HashMap<String, String>) -> Option<(String, String, String, ProviderId)> {
    let entry = list.sessions.iter().find(|e| e.id == sid)?;
    if let Some(record) = list.provider_sessions.get(sid) {
        return Some((record.provider.clone(), record.session_id.clone(), record.workspace.clone().unwrap_or_default(), entry.provider));
    }
    if entry.provider != ProviderId::Muse {
        return None;
    }
    let stamp = list.index.get(sid).and_then(|index| index.updated_at_us)?;
    let fresh = muse.get(sid).is_some_and(|source| *source == baaz_core::transcripts::source_now("muse", sid, Some(stamp)));
    let workspace = list.index.get(sid).and_then(|index| index.workspace_root.clone()).unwrap_or_default();
    fresh.then(|| ("muse".to_owned(), sid.to_owned(), workspace, entry.provider))
}

/// What this Mac serves beyond the first protocol, switched on as each lands.
const FEATURES_SERVED: &[&str] = &["browse", "older", "controls", "manage"];

/// The sessions a phone's query finds through the search index, best first,
/// each once. The query is quoted word by word before FTS5 reads it
/// ([`crate::search::query_sessions`]), so nothing in it is syntax.
pub(crate) fn search_ids(connection: &rusqlite::Connection, query: &str, limit: usize) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    crate::search::query_sessions(connection, query, limit).into_iter().map(|hit| hit.session_id).filter(|id| seen.insert(id.clone())).collect()
}

impl MacView for LiveModel<'_> {
    fn session(&self, sid: &str) -> Option<SessionFacts> {
        match self.runtime(sid) {
            Some(runtime) => {
                let mut facts = live::facts(runtime);
                facts.mode_cap = self.list.map(|list| {
                    let list = list.read(self.cx);
                    let project = list.sessions.iter().find(|e| e.id == sid).and_then(|e| e.project.clone()).unwrap_or_default();
                    baaz_core::projects::mode_name(live::phone_start_mode(&list.projects, &project, runtime.provider_kind())).to_owned()
                });
                Some(facts)
            }
            // Archived ones too: a phone can read and bring one back.
            None => self.entry(sid).filter(|e| browse_row(e).is_some()).map(|_| SessionFacts::default()),
        }
    }

    fn project_folder_exists(&self, project_id: &str) -> Option<bool> {
        self.projects.iter().find(|(p, _)| p.id == project_id).map(|(_, folder)| folder.is_dir())
    }

    fn provider(&self, id: &str) -> Option<ProviderInfo> {
        self.providers().into_iter().find(|p| p.id == id)
    }

    fn start_mode(&self, project_id: &str, provider: &str) -> Option<String> {
        let list = self.list?.read(self.cx);
        let provider = ProviderId::parse_known(provider)?;
        Some(baaz_core::projects::mode_name(live::phone_start_mode(&list.projects, project_id, provider)).to_owned())
    }
}

impl Model for LiveModel<'_> {
    fn mac_name(&self) -> String {
        self.mac_name.clone()
    }

    fn rows(&self) -> Vec<Row> {
        self.rows_by(project_row)
    }

    fn browse_rows(&self) -> Vec<Row> {
        self.rows_by(browse_row)
    }

    fn search(&self, query: &str, limit: usize) -> Vec<String> {
        crate::search::with_reader(|connection| search_ids(connection, query, limit)).unwrap_or_default()
    }

    fn features(&self) -> Vec<String> {
        FEATURES_SERVED.iter().map(|f| (*f).to_owned()).collect()
    }

    fn projects(&self) -> Vec<Project> {
        self.projects.iter().map(|(p, _)| p.clone()).collect()
    }

    fn providers(&self) -> Vec<ProviderInfo> {
        // A live session's model list is the provider's own answer: it
        // replaces the offline one for a new session.
        let mut providers = self.providers.to_vec();
        for info in providers.iter_mut().filter(|info| !info.models.is_empty()) {
            let listed = self.runtimes.values().map(|(rt, _)| rt.read(self.cx)).find(|rt| rt.provider_kind().as_str() == info.id).map(|rt| live::controls(rt).models);
            if let Some(models) = listed.filter(|models| !models.is_empty()) {
                info.models = models;
            }
        }
        providers
    }

    fn header(&self, sid: &str) -> Option<SessHeader> {
        let Some(runtime) = self.runtime(sid) else {
            // Kept, not open: read-only, never busy.
            let session = &self.stored.sessions.get(sid)?.session;
            let entry = self.entry(sid)?;
            return Some(SessHeader {
                title: entry.label.clone(),
                provider: entry.provider.as_str().to_owned(),
                cwd_name: std::path::Path::new(&session.cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                ..SessHeader::default()
            });
        };
        let session = runtime.session()?;
        let title = self.entry(sid).map(|e| e.label.clone()).unwrap_or_default();
        Some(SessHeader {
            title,
            provider: runtime.provider_kind().as_str().to_owned(),
            model: session.model.clone(),
            mode: serde_json::to_value(session.mode).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default(),
            plan: session.plan,
            cwd_name: std::path::Path::new(&session.cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            branch: session.branch.clone(),
            busy: runtime.turn.busy(),
            controls: Some(Box::new(live::controls(runtime))),
        })
    }

    fn transcript(&self, sid: &str) -> Option<&Session> {
        // A row the person cannot browse to (hidden, a side session) is
        // never read to a phone, however its id was learnt.
        if self.entry(sid).is_some_and(|e| baaz_remote::rows::browse_row(e).is_none()) {
            return None;
        }
        match self.runtime(sid) {
            Some(runtime) => runtime.session(),
            None => self.stored.sessions.get(sid).map(|kept| &kept.session),
        }
    }

    fn live(&self, sid: &str) -> bool {
        self.runtimes.contains_key(sid)
    }

    fn first_turn(&self, sid: &str) -> u32 {
        if self.runtimes.contains_key(sid) {
            return 0;
        }
        self.stored.sessions.get(sid).map_or(0, |kept| kept.first)
    }

    fn apply(&mut self, cmd: &Cmd, _now: u64) -> Applied {
        let refuse = |code: ErrorCode, message: &str| Applied::Now(Box::new(MacMsg::Error(WireError { cmd_id: Some(cmd.cmd_id.clone()), code, message: message.to_owned() })), None);
        let cmd_id = cmd.cmd_id.clone();
        if let Op::NewSession { project_id, provider, model, prompt, effort, mode } = &cmd.op {
            let Some((_, folder)) = self.projects.iter().find(|(p, _)| &p.id == project_id) else { return refuse(ErrorCode::BadRequest, "Unknown project") };
            let (project_id, folder, provider, model, prompt) = (project_id.clone(), folder.clone(), provider.clone(), model.clone(), prompt.clone());
            let (effort, mode) = (effort.clone(), mode.clone());
            self.later.push(OpenWork::New { cmd_id, project_id, folder, provider, model, prompt, effort, mode });
            return Applied::Later;
        }
        if matches!(cmd.op, Op::Rename { .. } | Op::Archive { .. } | Op::Unarchive { .. } | Op::Move { .. }) {
            self.later.push(OpenWork::Manage { cmd_id, op: cmd.op.clone() });
            return Applied::Later;
        }
        let Some(sid) = cmd.op.sid() else { return refuse(ErrorCode::Unsupported, "This Mac cannot do that") };
        if self.entry(sid).is_some_and(|e| e.archived) && !matches!(cmd.op, Op::DiffFiles { .. } | Op::DiffFile { .. }) {
            return refuse(ErrorCode::Unsupported, "Bring it back first");
        }
        let Some((runtime, _)) = self.runtimes.get(sid) else {
            // Words to a session no runtime holds: it opens in the background first.
            if let Op::Send { sid, text } = &cmd.op {
                self.later.push(OpenWork::Resume { cmd_id, sid: sid.clone(), text: text.clone() });
                return Applied::Later;
            }
            return refuse(ErrorCode::Unsupported, "Open this session on the Mac first");
        };
        let runtime = runtime.clone();
        match live::run(&runtime, &cmd.op, self.cx) {
            Ok(()) => Applied::Now(Box::new(MacMsg::Ack(Ack { cmd_id, ok: true, result: None })), Some(sid.to_owned())),
            Err(code) => refuse(code, "This Mac cannot do that"),
        }
    }
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
pub(crate) mod tests;
