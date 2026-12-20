//! The window's shared child connection and its event stream.

use aui::feedback::BannerKind;
use futures::{channel::mpsc::UnboundedReceiver, StreamExt as _};
use gpui::EventEmitter;
use provider::{ProviderError, ProviderEvent, SharedChildState};

use super::*;

pub(crate) enum HubEvent {
    Connected,
    StartFailed(ProviderError),
    ReconnectStarted,
    ReconnectFailed(ProviderError),
    Reattached {
        followed: Vec<String>,
        refused: Vec<(String, ProviderError)>,
    },
    Fact(Box<ProviderEvent>),
    Attention,
}

pub(crate) struct HubLink {
    // The window's lane registry and this handle share the same child slot.
    providers: crate::providers::Registry,
    socket: std::path::PathBuf,
    tasks: Vec<Task<()>>,
    #[cfg(feature = "probe")]
    mute_capture_banner: bool,
}

impl EventEmitter<HubEvent> for HubLink {}

impl WireCall for HubLink {
    fn wire_tasks(&mut self) -> &mut Vec<Task<()>> {
        &mut self.tasks
    }
}

impl HubLink {
    pub(super) fn new(providers: crate::providers::Registry, socket: std::path::PathBuf) -> Self {
        Self {
            providers,
            socket,
            tasks: Vec::new(),
            #[cfg(feature = "probe")]
            mute_capture_banner: false,
        }
    }

    pub(crate) fn state(&self) -> Option<SharedChildState> {
        self.providers.shared().map(|shared| shared.state())
    }

    #[cfg(feature = "probe")]
    pub(crate) fn mute_capture_banner(&mut self) {
        self.mute_capture_banner = true;
    }

    pub(super) fn compose_hub_status(&self) -> Option<(BannerKind, String)> {
        #[cfg(feature = "probe")]
        if self.mute_capture_banner {
            return None;
        }
        let name = crate::providers::shared_label();
        match self.state()? {
            SharedChildState::Starting => Some((BannerKind::Waiting, format!("Starting {name}…"))),
            SharedChildState::Reconnecting => Some((BannerKind::Waiting, format!("{name} disconnected, reconnecting…"))),
            SharedChildState::Down(reason) => Some((BannerKind::Error, format!("{name} is not running: {reason}"))),
            SharedChildState::Ready => None,
        }
    }

    pub(super) fn unavailable(&mut self, reason: String) {
        if let Some(shared) = self.providers.shared() {
            shared.set_down(reason);
        }
        self.show_connection_banner();
    }

    fn show_connection_banner(&mut self) {
        #[cfg(feature = "probe")]
        {
            self.mute_capture_banner = false;
        }
    }

    pub(super) fn shutdown(&self) {
        if let Some(shared) = self.providers.shared() {
            shared.shutdown();
        }
    }

    fn connect(&mut self, requested: String, cx: &mut Context<Self>) {
        let Some(shared_id) = crate::providers::Registry::shared_id() else { return };
        let Some(shared) = self.providers.shared() else { return };
        shared.set_starting();
        self.show_connection_banner();
        crate::log::boot_mark("connect-sent");
        let providers = self.providers.clone();
        let relay = crate::providers::terminal_relay(&self.socket);
        self.wire_call(cx, move || {
            let at = std::time::Instant::now();
            let shared = providers.shared().ok_or_else(|| ProviderError::Unavailable {
                reason: "no provider shares a child".into(),
            })?;
            let program = crate::providers::shared_program(shared_id, &requested)?;
            let out = conn::connect(shared, &program.to_string_lossy(), relay);
            crate::log::boot_mark(&format!("connect-work-done ok={} in={}ms", out.is_ok(), at.elapsed().as_millis()));
            out
        }, |this, result, cx| match result {
            Ok(connected) => {
                crate::log::boot_mark("connect-reply");
                crate::baaz_log!("connected to {} {}", connected.agent_name, connected.agent_version);
                if let Some(warning) = &connected.warning {
                    crate::baaz_log!("{warning}");
                }
                this.observe(connected.events, cx);
                cx.emit(HubEvent::Connected);
            }
            Err(error) => {
                this.unavailable(error.to_string());
                cx.emit(HubEvent::StartFailed(error));
            }
        });
    }

    /// This stream survives a respawn. Session views hear their own lanes.
    fn observe(&mut self, mut events: UnboundedReceiver<ProviderEvent>, cx: &mut Context<Self>) {
        self.tasks.push(cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                if this.update(cx, |this, cx| this.on_event(event, cx)).is_err() {
                    return;
                }
            }
        }));
    }

    fn on_event(&mut self, event: ProviderEvent, cx: &mut Context<Self>) {
        match event {
            ProviderEvent::ConnectionLost { .. } => {
                let tail = self.providers.shared().map(|shared| shared.stderr_tail()).unwrap_or_default();
                if tail.is_empty() {
                    crate::baaz_log!("muse serve exited; reconnecting");
                } else {
                    crate::baaz_log!("muse serve exited; reconnecting; stderr tail: {tail}");
                }
                self.respawn(cx);
                cx.emit(HubEvent::ReconnectStarted);
            }
            event @ (ProviderEvent::AccountChanged { .. }
                | ProviderEvent::LoginCompleted { .. }
                | ProviderEvent::UsageChanged { .. }
                | ProviderEvent::TurnRunning { .. }
                | ProviderEvent::TurnSettled { .. }
                | ProviderEvent::StatusChanged { .. }) => cx.emit(HubEvent::Fact(Box::new(event))),
            _ => cx.emit(HubEvent::Attention),
        }
    }

    fn retry(&mut self, requested: String, cx: &mut Context<Self>) {
        let Some(shared) = self.providers.shared() else { return };
        shared.forgive_crashes();
        if shared.started() {
            self.respawn(cx);
        } else {
            self.connect(requested, cx);
        }
    }

    /// A successful handshake brings the child up even if a session's
    /// re-attach was refused. Opens can proceed while that session shows
    /// its own lease notice or error.
    fn respawn(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.providers.shared() else { return };
        shared.set_reconnecting();
        self.show_connection_banner();
        let providers = self.providers.clone();
        self.wire_call(cx, move || {
            let shared = providers.shared().ok_or_else(|| ProviderError::Unavailable {
                reason: "no provider shares a child".into(),
            })?;
            shared.reconnect()
        }, |this, result, cx| match result {
            Ok(refused) => {
                let Some(shared) = this.providers.shared() else { return };
                if let Some(warning) = shared.schema_warning() {
                    crate::baaz_log!("{warning}");
                }
                shared.set_ready();
                cx.emit(HubEvent::Reattached { followed: shared.followed(), refused });
            }
            Err(error) => {
                this.unavailable(error.to_string());
                cx.emit(HubEvent::ReconnectFailed(error));
            }
        });
    }
}

impl Harness {
    pub(super) fn subscribe_to_hub(&mut self, cx: &mut Context<Self>) {
        cx.subscribe(&self.hub, |this: &mut Self, _, event: &HubEvent, cx| {
            match event {
                HubEvent::Connected => {
                    this.probe_account(cx);
                    cx.notify();
                }
                HubEvent::StartFailed(error) => this.shared_start_failed(error, cx),
                HubEvent::ReconnectFailed(error) => this.set_dialog(cx, Dialog {
                    title: conn::provider_title(error),
                    detail: error.to_string(),
                    kind: DialogKind::Error,
                    primary: "Reconnect",
                    action: DialogAction::Reconnect,
                    archive_target: None,
                }),
                HubEvent::Reattached { followed, refused } => {
                    this.apply_reattach(followed, refused, cx);
                    cx.notify();
                }
                HubEvent::ReconnectStarted => {
                    this.shared_connection_changed(cx);
                    this.check_attention(cx);
                }
                HubEvent::Fact(event) => {
                    this.on_hub_event(event.as_ref().clone(), cx);
                    this.check_attention(cx);
                }
                HubEvent::Attention => this.check_attention(cx),
            }
        }).detach();
    }

    fn shared_start_failed(&mut self, error: &ProviderError, cx: &mut Context<Self>) {
        if crate::provider_status::muse_known_installed() {
            self.set_dialog(cx, Dialog {
                title: format!("{} could not be started", crate::providers::shared_label()),
                detail: error.to_string(),
                kind: DialogKind::Error,
                primary: "Try again",
                action: DialogAction::Reconnect,
                archive_target: None,
            });
        } else {
            crate::baaz_log!("muse not started: {error}");
        }
        crate::provider_status::note_muse_account_unread();
        self.settle_muse_unavailable(cx);
    }

    pub(crate) fn connect(&mut self, cx: &mut Context<Self>) {
        let program = self.args.program.clone();
        self.hub.update(cx, |hub, cx| hub.connect(program, cx));
    }

    pub(crate) fn retry_hub(&mut self, cx: &mut Context<Self>) {
        let program = self.args.program.clone();
        self.hub.update(cx, |hub, cx| hub.retry(program, cx));
    }

    /// Park the child and settle the list of local and provider rows.
    pub(crate) fn muse_unavailable(&mut self, reason: String, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, _| hub.unavailable(reason));
        self.settle_muse_unavailable(cx);
    }

    fn settle_muse_unavailable(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.active.clone() {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_shared_child_starting(false, cx)));
        }
        self.settle_list_without_muse(cx);
        cx.notify();
    }

    /// When the child is down or signed out, show the rows the sidebar
    /// already holds instead of waiting for a `session/list` reply.
    pub(crate) fn settle_list_without_muse(&mut self, cx: &mut Context<Self>) {
        if !self.session_list.read(cx).sessions_loaded {
            self.session_list.update(cx, |list, _| list.sessions_loaded = true);
            self.merge_provider_rows(cx);
            self.invalidate_list(cx);
        }
    }

    /// Apply account, usage and row facts from the hub to the window.
    /// Session views receive their own lanes.
    pub(super) fn on_hub_event(&mut self, event: ProviderEvent, cx: &mut Context<Self>) {
        match event {
            // Sign-in rides the account events; the session views never
            // see them.
            event @ (ProviderEvent::AccountChanged { .. } | ProviderEvent::LoginCompleted { .. }) => {
                self.on_account_event(event, cx);
            }
            // A new reading keeps the tier live past its boot-time one: the
            // footer meter and the banner follow through `push_tier`.
            ProviderEvent::UsageChanged { report } => self.provider_model.update(cx, |model, cx| model.apply_usage_changed(&report, cx)),
            // A Muse turn on the shared connection. Rows, records and titles
            // follow the view's own lane (`ProviderTurnAccepted` /
            // `ProviderTurnFinished`), like every provider (docs/70); this
            // stream only moves the one row's live state — for a session
            // with no view here (the muse CLI, another window), and for a
            // viewed one whose turn started elsewhere, which raises no
            // admission in this window. `sync_row_live` declines a start
            // the open view has already seen finish. Never a relist.
            ProviderEvent::TurnRunning { session_id, .. } => {
                self.sync_row_live(&session_id, true, cx);
            }
            ProviderEvent::TurnSettled { session_id, outcome, .. } => {
                // The turn's terminal, recorded into the row and the store: a
                // failed turn's message is what `Failed` stands on, and a
                // later success (or a retry's start) stands it down. Only
                // this stream carries the outcome, so it records for every
                // Muse session, viewed or not.
                let stopped = matches!(outcome, provider::facts::TurnOutcome::Interrupted);
                let (failed, error) = match outcome {
                    provider::facts::TurnOutcome::Failed { message, .. } => (true, message),
                    _ => (false, None),
                };
                self.sync_row_live(&session_id, false, cx);
                self.record_turn_outcome(&session_id, failed, error.as_deref(), stopped, cx);
                // A finished turn is when the index has something new to say
                // about the session; the read is fingerprinted and cheap.
                self.load_index(cx);
            }
            // A loaded session's `(status, attention)` flipped: folded into
            // the row for sessions whose view is not open; the open session
            // then overlays its own truth, which is fresher than any
            // listing.
            ProviderEvent::StatusChanged { session_id, running, attention } => {
                if !self.is_side_session(&session_id, cx) {
                    let found = self.session_list.update(cx, |list, _| {
                        list.sessions
                            .iter_mut()
                            .find(|entry| entry.id == session_id)
                            .map(|entry| entry.apply_status_changed(running, &attention))
                            .is_some()
                    });
                    if found {
                        self.invalidate_list(cx);
                    }
                }
                self.sync_row_live(&session_id, false, cx);
            }
            _ => return,
        }
        self.shared_connection_changed(cx);
    }

    fn shared_connection_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.active.clone() {
            let runtime = view.read(cx).runtime().clone();
            self.title_from_transcript(&runtime, cx);
        }
        cx.notify();
    }

    fn apply_reattach(
        &mut self,
        followed: &[String],
        refused: &[(String, ProviderError)],
        cx: &mut Context<Self>,
    ) {
        // Every followed session the respawned child re-attached has
        // its lease back; one it would not re-attach keeps its view
        // and history: another window holding it reads as the lease
        // notice, anything else says what went wrong.
        for session_id in followed {
            if refused.iter().any(|(id, _)| id == session_id) {
                continue;
            }
            if let Some(view) = self.find_view(session_id, cx) {
                view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.note_resumed(cx)));
            }
        }
        for (session_id, error) in refused {
            let view = self.find_view(session_id, cx);
            match error.hint() {
                provider::RefusalHint::HeldElsewhere => {
                    crate::baaz_log!("reconnect resume of {session_id} rejected ({error}); lease notice on the view");
                    if let Some(view) = view {
                        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_lease_lost(LEASE_NOTICE, cx)));
                    }
                }
                provider::RefusalHint::StaleHistory => {
                    crate::baaz_log!("reconnect resume of {session_id} hit a stale history ({error}); history stays");
                }
                _ => {
                    crate::baaz_log!("reconnect resume of {session_id} failed: {error}");
                    if let Some(view) = view {
                        let text = error.to_string();
                        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.show_banner(&text, cx)));
                    }
                }
            }
        }
    }

    /// Bring up a child that was parked at launch when a session needs it.
    pub(crate) fn ensure_muse_started(&mut self, cx: &mut Context<Self>) {
        if self.args.offline || self.args.replay.is_some() {
            return;
        }
        if matches!(self.hub.read(cx).state(), Some(SharedChildState::Down(_)))
            && crate::providers::Registry::shared_id().is_some_and(crate::provider_status::provider_enabled) {
            self.connect(cx);
        }
    }
}
