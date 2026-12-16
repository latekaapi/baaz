//! Opening a session on a provider lane (Claude Code, Codex, Muse on the
//! seam): the background `OpenSession`, the draft drawn on the click and
//! its landing, failure, timeout and retry, the provisional-id rekey, and
//! reopening or forking a stored provider session.
//!
//! Part of [`Harness`]; see [`crate::app`] for what the entity owns.

use super::*;

/// How long a provider draft drawn on the click waits for its child to
/// answer `OpenSession` before its view fails, visibly. The handshakes
/// measured 7 ms (Claude Code) to 1.7 s (Codex); this is for a child that
/// hangs.
const PROVIDER_OPEN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Everything one provider `OpenSession` admitted, carried from the
/// background turn that connected it to the UI thread that opens its view.
struct ProviderOpen {
    provider_id: ProviderId,
    provider: provider::Provider,
    events: futures::channel::mpsc::UnboundedReceiver<provider::ProviderEvent>,
    session_id: String,
    project: Option<String>,
    workspace: String,
    /// The provider's own display title from the ack, when it supplied
    /// one: the label ladder's fallback under a generated title.
    title: Option<String>,
    /// Which open this is ([`OpenState::next_open`]): `finish`
    /// lands only the newest ask, so a late-finishing earlier open never
    /// steals focus or the send.
    epoch: u64,
    /// The resume was refused because another window holds the session
    /// ([`provider::RefusalHint::HeldElsewhere`]): the lane still lands,
    /// read-only under the lease notice.
    lease_held: bool,
    /// The stored ACP transcript can be read, but the agent cannot continue it.
    continuation_notice: Option<String>,
    /// The session's history from Baaz's own transcript store, when it held
    /// a fresh copy: the view shows these, and the provider
    /// resumed without sending history.
    stored_turns: Option<Vec<aui_protocol::Turn>>,
    /// The stopped replies Baaz kept, when the provider
    /// sends the history itself: it may not have their words.
    stopped_turns: Vec<crate::transcripts::KeptStop>,
    /// The model a fresh open started its thread on, for a provider whose
    /// thread takes its model at its start
    /// ([`provider::ProviderTrait::ModelAtThreadStart`]): the landing notes
    /// it on the runtime, so a different pick before the first turn
    /// restarts the session rather than switching it. `None` for every
    /// resume and fork, and for every other provider.
    fresh_thread_model: Option<Option<String>>,
    /// Where the session was branched from, for a branch that opens or
    /// reopens. Its first row names the source, and it is never
    /// a draft — its history is the source's.
    origin: Option<crate::session::ForkOrigin>,
    /// The mode an existing session (or a branch) was resumed in, which the
    /// provider may not report before its first turn: the view stands on it
    /// until it does. `None` for a fresh open.
    resumed_in: Option<aui_protocol::PermissionMode>,
}

/// A freshly opened draft, whose connection can already be reaped while
/// its view waits to switch to the minted id on disk.
struct OpenedDraft {
    provider_id: ProviderId,
    provider: crate::wire::SharedProvider,
    events: futures::channel::mpsc::UnboundedReceiver<provider::ProviderEvent>,
    session_id: String,
    project: Option<String>,
    workspace: String,
    title: Option<String>,
    fresh_thread_model: Option<Option<String>>,
}

/// The branch record's word on where `session` came from, for its first row
/// on a reopen; `None` for a session that is no branch. Blocking.
fn recorded_origin(state_dir: &std::path::Path, session: &str) -> Option<crate::session::ForkOrigin> {
    let session = session.to_owned();
    let source = crate::db::read(crate::db::path_in(state_dir), move |db| baaz_core::db::branches::source_of(&db.conn, &session).ok().flatten()).flatten()?;
    Some(crate::session::ForkOrigin { source, ..Default::default() })
}

/// The work of every fresh provider open: spawn the child through the
/// factory and ask it for a session with `OpenSession`, carrying
/// `request_id` (Claude Code's `--session-id`; Codex mints its own thread
/// id). Blocks unless the factory lands inline, so it runs through
/// [`Harness::run_open`].
#[allow(clippy::too_many_arguments)]
fn provider_open_work(
    factory: crate::providers::Registry,
    provider_id: ProviderId,
    request_id: String,
    workspace_bg: String,
    extras: OpenExtras,
    project: Option<String>,
    workspace: String,
    epoch: u64,
    cancelled: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<ProviderOpen, crate::app::OpenFailed> {
    let OpenExtras { model_provider, mode, model, agent } = extras;
    // docs/93: a Claude lane opens on one account, named here so the
    // session can be bound to it once it has an id.
    let account = (provider_id == ProviderId::ClaudeCode).then(|| match agent.as_deref() {
        Some(choice) => crate::providers::choice_account(choice).map(str::to_owned),
        None => crate::db::read(crate::db::path(), |db| baaz_core::claude_accounts::default_account(&db.conn).ok().flatten()).flatten(),
    });
    let provider = match (&account, agent) {
        (Some(account), _) => factory.open_claude_account(account.as_deref())?,
        (None, Some(agent)) => factory.open_acp_agent(&agent)?,
        (None, None) => factory.open(provider_id)?,
    };
    let fresh_thread_model = provider_id.has(provider::ProviderTrait::ModelAtThreadStart).then(|| model.clone());
    #[cfg(not(all(test, feature = "probe")))]
    let (provider, events) = conn::gate(provider);
    // `model` is `None` unless the provider's thread takes its model at
    // its start ([`thread_start_model`]): there it is the model the
    // session will use, so its first turn is no model switch. Elsewhere the
    // model the chip reads from the person's setup (env, `claude` settings)
    // never reaches the child — no `--model` flag without a pick — so the
    // CLI resolves its own default exactly as before.
    // A session in one of Baaz's worktrees starts its child with the
    // worktree's variables, so the agent's own commands see
    // its port block.
    let env = baaz_core::worktrees::env_for_folder(&crate::store::support_dir(), std::path::Path::new(&workspace_bg));
    let ack = provider
        .send(provider::Command::OpenSession {
            request_id,
            workspace: Some(workspace_bg),
            model,
            model_provider,
            mode,
            env,
        })
        // The child is about to go with the provider: its stderr travels
        // with the refusal, for the failure view's well (docs/71 §3).
        .map_err(|error| crate::app::OpenFailed { error, stderr: provider.stderr_tail() })?;
    // Tests drain after the send, synchronously on the test
    // executor: no forwarding thread ever wakes the lane task.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    let (mut provider, events) = conn::gate_sync(provider);
    #[cfg(not(all(test, feature = "probe")))]
    let mut provider = provider;
    // The app quit while this open was on the wire: its child would
    // outlive every view, so it is hung up here, on this thread.
    if cancelled.is_some_and(|cancelled| cancelled.load(std::sync::atomic::Ordering::SeqCst)) {
        provider.shutdown();
        return Err(provider::ProviderError::Unavailable { reason: "Baaz is quitting".into() }.into());
    }
    if let (provider::Ack::Session { session_id, .. }, Some(Some(account))) = (&ack, &account) {
        let (session, account) = (session_id.clone(), account.clone());
        crate::db::call(crate::db::path(), move |db| {
            let _ = baaz_core::db::sessions::ensure_session(&db.conn, "claude-code", &session, baaz_core::db::sessions::ORIGIN_BAAZ);
            let _ = baaz_core::claude_accounts::bind_session(&db.conn, &session, Some(&account));
        });
    }
    match ack {
        provider::Ack::Session { session_id, title, .. } => Ok(ProviderOpen {
            provider_id,
            provider,
            events,
            session_id,
            project,
            workspace,
            title,
            epoch,
            lease_held: false, continuation_notice: None,
            stored_turns: None, stopped_turns: Vec::new(),
            fresh_thread_model,
            origin: None,
            resumed_in: None,
        }),
        other => Err(provider::ProviderError::Rejected {
            reason: format!("OpenSession answered {other:?} instead of a session"),
        }
        .into()),
    }
}

/// What one `OpenSession` carries beyond its workspace, per the provider's
/// registry properties ([`Harness::open_extras`]): the model vendor its
/// requests route to, and the approval mode it starts in — `None` when
/// the host's default posture should stand.
pub(crate) struct OpenExtras {
    agent: Option<String>,
    model_provider: Option<String>,
    pub(crate) mode: Option<aui_protocol::PermissionMode>,
    /// The model the thread starts on: set by the caller through
    /// [`thread_start_model`], `None` from [`Harness::open_extras`].
    model: Option<String>,
}

/// The model a new draft on `provider_id` asks for:
/// a switch's carried pick only (a restart on a model; a provider switch
/// carries none, so the new provider starts on its own default), else the
/// carried pick or the remembered one (`remembered`) — and never the
/// provider's own name for its default.
pub(crate) fn draft_start_model(
    provider_id: ProviderId,
    switch: bool,
    carried: Option<String>,
    remembered: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let model = if switch { carried } else { carried.or_else(remembered) };
    model.filter(|model| !names_the_default(provider_id, model))
}

/// Whether `model` is `provider_id`'s name for its own default model —
/// Claude Code's `default` row — which a fresh thread already runs, so a
/// start never sends it.
pub(crate) fn names_the_default(provider_id: ProviderId, model: &str) -> bool {
    provider_id.descriptor().model_menu.default_id == Some(model)
}

/// The model an open on `provider_id` names at its start: `model` when the
/// provider's thread takes its model there
/// ([`provider::ProviderTrait::ModelAtThreadStart`] — a later first-turn
/// pick would be a switch, paid for in every later request), else `None`,
/// so the CLI resolves its own default.
fn thread_start_model(provider_id: ProviderId, model: Option<String>) -> Option<String> {
    model.filter(|model| !model.is_empty() && provider_id.has(provider::ProviderTrait::ModelAtThreadStart))
}

/// The model an agent named for a session just opened, as the id
/// this provider takes. The catalog is the open session's own, so a word
/// nobody could check before ("wonder", with no such session open yet) is
/// checked before the first send; one it does not have fails the open with
/// the list. A thread that took its model at its start keeps the word, and
/// so does Claude Code, which takes ids its list leaves out.
fn name_model(open: Result<ProviderOpen, crate::app::OpenFailed>, model: Option<String>) -> (Result<ProviderOpen, crate::app::OpenFailed>, Option<String>) {
    let (mut open, word) = match (open, model) {
        (Ok(open), Some(word)) if !open.provider_id.has(provider::ProviderTrait::ModelAtThreadStart) && !open.provider_id.descriptor().model_menu.accepts_unlisted => (open, word),
        other => return other,
    };
    let listed: Vec<(String, String)> = match open.provider.send(provider::Command::ListModels { session: Some(open.session_id.clone()) }) {
        Ok(provider::Ack::ModelCatalog { models, .. }) => models.into_iter().map(|m| (m.id, m.label)).collect(),
        _ => Vec::new(),
    };
    match crate::orchestra::check_model(open.provider_id.label(), &word, &listed) {
        Ok(id) => (Ok(open), Some(id)),
        Err(refusal) => {
            open.provider.shutdown();
            (Err(provider::ProviderError::Rejected { reason: refusal.message }.into()), None)
        }
    }
}

/// A branch's name: its source's and "(branch)", numbered from the second
/// on, so two branches of one session are told apart in the list.
pub(super) fn branch_name(source: &str, taken: impl Fn(&str) -> bool) -> String {
    (1..).map(|n| if n == 1 { format!("{source} (branch)") } else { format!("{source} (branch {n})") }).find(|name| !taken(name)).unwrap_or_default()
}

impl Harness {
    /// The approval mode a provider session opens (or reopens) in: the
    /// command line's `--approval-mode` first, then the project's last
    /// chip pick (`ModeSelected` writes it), else the seam's default. Always
    /// a mode, and always sent: the adapter starts the child in it and
    /// reports it back, so the chip shows what was asked for until the
    /// child says otherwise — never a default nobody sent.
    /// The model a new session on `provider_id` in `project` asks for: the
    /// last one picked for that provider there. A stored Muse default rides
    /// only while the cached Muse catalog still names it. Otherwise the server's default
    /// stands instead; no other provider's default ever meets Muse's catalog.
    pub(crate) fn start_model(&self, provider_id: ProviderId, project: Option<&str>, cx: &gpui::App) -> Option<String> {
        let picks = self.session_list.read(cx).projects.picks(project.and_then(|id| self.session_list.read(cx).projects.find(id)));
        let remembered = picks.model_for(provider_id.as_str());
        if provider_id.has(provider::ProviderTrait::CatalogFlagsSessionModel) {
            return projects::muse_start_model(remembered, &self.muse_catalog_ids(cx));
        }
        remembered
    }

    /// What an open on `provider_id` carries beyond its workspace
    /// ([`OpenExtras`]). A provider that routes a model vendor through the
    /// open ([`provider::ProviderTrait::RoutesModelVendor`]) names it — the
    /// new-session pick's own spelling when that is a vendor (`echo` in a
    /// scripted run), else none, its own choice — and starts in the host's
    /// default posture unless a mode was picked; every other provider
    /// carries `mode`, the mode the chip stands on.
    fn open_extras(
        &self,
        provider_id: ProviderId,
        mode: aui_protocol::PermissionMode,
        workspace: Option<&str>,
        project: Option<&str>, cx: &gpui::App) -> OpenExtras {
        if !provider_id.has(provider::ProviderTrait::RoutesModelVendor) {
            return OpenExtras { model_provider: None, mode: Some(mode), model: None, agent: None };
        }
        // Baaz's own name for the provider is no route of its: named one it
        // does not know, Muse reports no model for the session.
        let model_provider =
            Some(self.new_provider(cx)).filter(|name| self.new_provider_id(cx) == Some(provider_id) && *name != provider_id.as_str()).map(str::to_owned);
        let mode = self.args.approval_mode.or_else(|| {
            let list = self.session_list.read(cx);
            list.projects.picks(list.projects.resolve(workspace, project)).mode_for(provider_id.as_str())
        });
        OpenExtras { model_provider, mode, model: None, agent: None }
    }

    /// The Claude account `project` pins for its new sessions, if any
    /// (docs/93 4.4).
    fn project_claude_account(&self, project: Option<&str>, cx: &gpui::App) -> Option<String> {
        // A pin on a removed account no longer applies: the global default does.
        let pin = self.session_list.read(cx).projects.find(project?)?.claude_account.clone()?;
        (pin.is_empty() || crate::settings_claude_accounts::accounts_now().iter().any(|a| a.id == pin)).then_some(pin)
    }

    /// The mode a new `provider_id` session opens in: the flag, else that
    /// provider's stored mode for the project (per project
    /// per provider), else the seam's default.
    pub(crate) fn provider_open_mode(
        &self,
        provider_id: ProviderId,
        workspace: Option<&str>,
        project: Option<&str>,
        cx: &gpui::App,
    ) -> aui_protocol::PermissionMode {
        self.args
            .approval_mode
            .or_else(|| {
                let list = self.session_list.read(cx);
                list.projects.picks(list.projects.resolve(workspace, project)).mode_for(provider_id.as_str())
            })
            .unwrap_or_default()
    }

    /// The mode an existing session opens in again: the flag, else the one
    /// it last stood in — never what another session in its project
    /// was put in since. One with none kept takes [`Self::provider_open_mode`],
    /// and never a freer one than the provider starts in: that pick
    /// was made for another session.
    pub(crate) fn kept_mode(
        &self,
        session_id: &str,
        provider_id: ProviderId,
        workspace: Option<&str>,
        project: Option<&str>,
        cx: &gpui::App,
    ) -> aui_protocol::PermissionMode {
        let kept = || self.kept_standing(session_id, cx).map(|(mode, _)| mode);
        self.args.approval_mode.or_else(kept).unwrap_or_else(|| {
            let picked = self.provider_open_mode(provider_id, workspace, project, cx);
            std::cmp::min_by_key(picked, Default::default(), |mode| baaz_core::tasks::permission_rank(*mode))
        })
    }

    pub(super) fn kept_standing(&self, session_id: &str, cx: &gpui::App) -> Option<(aui_protocol::PermissionMode, bool)> {
        self.session_list.read(cx).overrides.get(session_id).and_then(|meta| projects::parse_standing(meta.mode.as_deref()?))
    }

    /// Put an opened session's runtime back as it last stood: in the mode it
    /// was `resumed_in` (an Ask session never reads as Auto meanwhile),
    /// in plan mode, and on its effort, whatever level the
    /// provider's own thread stood on: a pick with no turn after it never
    /// reached that thread.
    fn restore_picks(&self, view: &Entity<SessionView>, session_id: &str, resumed_in: Option<aui_protocol::PermissionMode>, cx: &mut Context<Self>) {
        if let Some(mode) = resumed_in {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, _| rt.stand_on_mode(mode)));
        }
        let kept = self.session_list.read(cx).overrides.get(session_id).and_then(|meta| projects::parse_effort(meta.effort.as_deref()?));
        if self.kept_standing(session_id, cx).is_some_and(|(_, plan)| plan) {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_plan(true, cx)));
        }
        // No stored level means Default on resume. Hold it until the
        // next turn. Fresh drafts can still adopt a reported level.
        if resumed_in.is_some() || kept.is_some() {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.hold_effort(kept, cx)));
        }
    }

    /// Open a new Claude Code / Codex session: connect and `OpenSession` on
    /// the background executor (both block), then construct the lane view and
    /// make it the visible session. What `new_session_in` calls when the
    /// switcher's pick is not muse.
    ///
    /// A failure lands the inline open-failure state (see
    /// [`Self::fail_provider_open`]) — and opens nothing, never a silent
    /// muse fallback. A failed provider SWITCH still dialogs (Y2b).
    pub(crate) fn open_on_provider(
        &mut self,
        provider_id: ProviderId,
        project: Option<String>,
        workspace: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_on_provider_in(provider_id, project, workspace, (None, None), window, cx);
    }

    /// [`Self::open_on_provider`] in `mode` when one is given — a hand-off
    /// carries its source's — else in
    /// [`Self::provider_open_mode`]'s.
    pub(crate) fn open_on_provider_in(
        &mut self,
        provider_id: ProviderId,
        project: Option<String>,
        workspace: String,
        (mode, agent): (Option<aui_protocol::PermissionMode>, Option<String>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_menu_sources(std::path::PathBuf::from(workspace.clone()), cx);
        // The switch lands on the round-trip below, like the muse path: the
        // session verbs wait for it instead of acting on the session that is
        // still open. Whichever open the user asked for last wins: this
        // ask's epoch travels into the background work, and
        // `finish_provider_open` drops any finish that is no longer current.
        let epoch = self.open_state.begin_open();
        // The window's factory (on `--no-connect` / `--replay`, the scripted
        // stand-in: what lets `new;setprovider:claude-code` end on a
        // provider lane offline). A disabled provider opens over the
        // stand-in too, plus the quiet banner — readable, resumable, and
        // sending nothing anywhere.
        let factory = if agent.is_some() { self.providers.clone() } else { self.lane_factory(provider_id) };
        let inline = factory.lands_inline();
        let workspace_bg = workspace.clone();
        let mode = mode.unwrap_or_else(|| self.provider_open_mode(provider_id, Some(&workspace), project.as_deref(), cx));
        // The terminal relay's route: the request id is the session id the
        // bridge will answer for (Claude Code takes it as `--session-id`;
        // Codex's bridge answers for it until the minted thread id lands) —
        // so it is registered with the service BEFORE the open runs.
        let request_id = provider::new_request_id();
        self.register_terminal_session(
            &request_id,
            std::path::PathBuf::from(workspace.clone()),
            provider_id.as_str(),
            cx,
        );
        // What Retry re-runs when this fresh open fails: cloned up front,
        // because `work` below moves the originals into the background.
        let retry_new =
            ProviderOpenRetry::OpenNew { project: project.clone(), workspace: workspace.clone(), draft: String::new(), agent: agent.clone() };
        // The thread id replaces this request id on the view once the lane
        // lands (Codex mints one server-side): carried into the finish below
        // so the relay keeps routing the bridge's `--session <request_id>`
        // calls at the lane's browser and tabs.
        let alias_from = request_id.clone();
        let mut extras = self.open_extras(provider_id, mode, Some(&workspace), project.as_deref(), cx);
        // docs/93 4.4: a Claude session with no account picked takes its
        // project's pin, else the global default (read in the open).
        extras.agent = agent.or_else(|| {
            (provider_id == ProviderId::ClaudeCode).then(|| self.project_claude_account(project.as_deref(), cx)).flatten()
                .map(|id| format!("{}{id}", crate::providers::CLAUDE_ACCOUNT_CHOICE))
        });
        extras.model = thread_start_model(provider_id, self.start_model(provider_id, project.as_deref(), cx));
        let cancelled = std::sync::Arc::clone(&self.open_state.provider_opens_cancelled);
        let work = move || {
            provider_open_work(factory, provider_id, request_id, workspace_bg, extras, project, workspace, epoch, Some(cancelled))
        };
        self.run_open(inline, work, move |this, result, window, cx| match result {
            Ok(open) => {
                this.terminal_service.alias_session(&alias_from, &open.session_id, cx);
                this.finish_provider_open(open, window, cx);
            }
            Err(error) => {
                // A stale open's failure belongs to nobody: it must not
                // clear the current switch, unlock its view, or dialog.
                if !this.open_state.is_current_open(epoch) {
                    crate::baaz_log!(
                        "provider open failed for a stale ask ({}): {error}",
                        provider_id.label()
                    );
                    this.browser.update(cx, |browser, _| browser.agent.drop_untargeted_parcels());
                    return;
                }
                // No switch is coming: release the session verbs waiting on
                // it, like the failed `session/start` arm does.
                crate::baaz_log!("provider open failed ({}): {error}", provider_id.label());
                this.fail_provider_open(provider_id, error, retry_new, None, window, cx);
            }
        }, window, cx);
    }

    /// open a worker's session in the background — the
    /// lane connects and opens like any new session (on `model`, in `mode`,
    /// in `workspace`), gets its record and sidebar row, and is parked live
    /// in the registry, never activated: what the person is looking at stays
    /// on screen. `then` hears the session id (or why it failed).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_worker(
        &mut self,
        provider_id: ProviderId,
        model: Option<String>,
        mode: aui_protocol::PermissionMode,
        project: Option<String>,
        workspace: String,
        then: impl FnOnce(&mut Self, Result<String, String>, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !crate::provider_status::provider_enabled(provider_id) {
            then(self, Err(format!("{} is switched off in Settings", provider_id.label())), cx);
            return;
        }
        let factory = self.providers.clone();
        let inline = factory.lands_inline();
        let request_id = provider::new_request_id();
        self.register_terminal_session(&request_id, std::path::PathBuf::from(workspace.clone()), provider_id.as_str(), cx);
        let mut extras = self.open_extras(provider_id, mode, Some(&workspace), project.as_deref(), cx);
        extras.mode = Some(mode);
        extras.model = thread_start_model(provider_id, model.clone());
        let alias_from = request_id.clone();
        let (workspace_bg, model_bg) = (workspace.clone(), model.clone());
        let work = move || {
            let open = provider_open_work(factory, provider_id, request_id, workspace_bg, extras, project, workspace, 0, None);
            name_model(open, model_bg)
        };
        self.run_open(inline, work, move |this, (result, model), window, cx| match result {
            Ok(open) => {
                this.terminal_service.alias_session(&alias_from, &open.session_id, cx);
                let id = this.finish_worker_open(open, model, window, cx);
                then(this, Ok(id), cx);
            }
            Err(error) => then(this, Err(error.error.to_string()), cx),
        }, window, cx);
    }

    /// resume a worker's session after a restart, in the
    /// background like [`Self::open_worker`] — the provider's own files are
    /// the authority, and nothing is activated. `then` hears the
    /// session id, or why it could not resume.
    pub(crate) fn reopen_worker(
        &mut self,
        session_id: &str,
        mode: aui_protocol::PermissionMode,
        then: impl FnOnce(&mut Self, Result<String, String>, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let record = self.session_list.read(cx).provider_sessions.get(session_id).cloned();
        let Some(record) = record else {
            then(self, Err(format!("no record of session {session_id}")), cx);
            return;
        };
        let Some(provider_id) = ProviderId::parse_known(&record.provider) else {
            then(self, Err(format!("unknown provider {}", record.provider)), cx);
            return;
        };
        let factory = self.lane_factory(provider_id);
        let inline = factory.lands_inline();
        self.ensure_provider_started(provider_id, cx);
        let workspace = record.workspace.clone().unwrap_or_else(|| self.workspace(cx));
        self.register_terminal_session(&record.session_id, std::path::PathBuf::from(workspace.clone()), record.provider.as_str(), cx);
        let project = self.session_list.read(cx).overrides.get(&record.session_id).and_then(|meta| meta.project.clone());
        let work = move || -> Result<ProviderOpen, crate::app::OpenFailed> {
            let provider = factory.open_existing(provider_id, &record.session_id)?;
            #[cfg(not(all(test, feature = "probe")))]
            let (provider, events) = conn::gate(provider);
            let env = baaz_core::worktrees::env_for_folder(&crate::store::support_dir(), std::path::Path::new(&workspace));
            let kept_fork = kept_fork(&record.session_id);
            let session_id = crate::provider_sessions::send_resume(&provider, &record, &provider::new_request_id(), Some(mode), env, false, kept_fork)
                .map_err(|error| crate::app::OpenFailed { error, stderr: provider.stderr_tail() })?;
            #[cfg(feature = "probe")]
            #[cfg(test)]
            let (provider, events) = conn::gate_sync(provider);
            Ok(ProviderOpen { provider_id, provider, events, session_id, project, workspace, title: None, epoch: 0, lease_held: false, continuation_notice: None, stored_turns: None, stopped_turns: Vec::new(), fresh_thread_model: None, origin: None, resumed_in: Some(mode) })
        };
        self.run_open(inline, work, move |this, result, window, cx| match result {
            Ok(open) => {
                let id = this.finish_worker_open(open, None, window, cx);
                then(this, Ok(id), cx);
            }
            Err(error) => then(this, Err(error.error.to_string()), cx),
        }, window, cx);
    }

    /// Land a worker's lane: its view, record and row, parked live.
    fn finish_worker_open(&mut self, open: ProviderOpen, model: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> String {
        let ProviderOpen { provider_id, provider, events, session_id, project, workspace, title, fresh_thread_model, resumed_in, .. } = open;
        self.register_terminal_session(&session_id, std::path::PathBuf::from(workspace.clone()), provider_id.as_str(), cx);
        let host = SessionHost {
            provider_id: provider_id.as_str().to_owned(),
            workspace: workspace.clone(),
            overlays: self.overlays.clone(),
            capture: self.capture.clone(),
            terminal_host: Some(self.terminal_host(cx)),
        };
        let view = cx.new(|cx| SessionView::new_on_provider(session_id.clone(), provider, events, host, window, cx));
        self.restore_picks(&view, &session_id, resumed_in, cx);
        crate::baaz_log!("worker lane open provider={} session={session_id} workspace={workspace}", provider_id.as_str());
        // A writer's worktree is tied to its worker here too (the record
        // links it, as for any session).
        self.record_provider_open(provider_id, &session_id, project, workspace, title, cx);
        if let Some(started_on) = fresh_thread_model {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, _| rt.note_fresh_thread(started_on)));
        }
        if let Some(model) = model.filter(|m| !m.is_empty()) {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model(&model, cx)));
        }
        self.registry.park(session_id.clone(), view, cx);
        self.registry.resubscribe(self.active.as_ref(), cx);
        self.push_branch_counts(cx);
        // Nothing on screen changes: its row arrives through the list.
        session_id
    }

    /// The factory an open on `provider_id` runs through: the window's, or
    /// — for a provider switched off in Settings — the scripted stand-in,
    /// with the quiet banner noted for the landing view.
    fn lane_factory(&mut self, provider_id: ProviderId) -> crate::providers::Registry {
        if crate::provider_status::provider_enabled(provider_id) {
            return self.providers.clone();
        }
        self.open_state.pending_disabled_notice = Some(provider_id);
        self.providers.stand_in()
    }

    /// Run an open's `work` and land its result in `then`. Off the UI
    /// thread (`wire_call_in`): every open spawns or waits for a child and
    /// blocks. Inline, in this update, when the factory
    /// [lands inline](crate::providers::Registry::lands_inline): the
    /// scripted stand-in never blocks, and a scripted open has always landed
    /// in the same update as its click — the same work, the same landing.
    fn run_open<T, W, F>(&mut self, inline: bool, work: W, then: F, window: &mut Window, cx: &mut Context<Self>)
    where
        T: Send + 'static,
        W: FnOnce() -> T + Send + 'static,
        F: FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    {
        if inline {
            let result = work();
            then(self, result, window, cx);
        } else {
            self.wire_call_in(cx, work, then);
        }
    }

    /// Land a connected provider session: construct its lane view and
    /// register it everywhere [`Self::open`] registers muse views — the
    /// drafts map, the project override, the local record with its sidebar
    /// row, and the centre pane with the composer focused — so it becomes
    /// the visible session.
    fn finish_provider_open(&mut self, open: ProviderOpen, window: &mut Window, cx: &mut Context<Self>) {
        let ProviderOpen { provider_id, mut provider, events, session_id, project, workspace, title, epoch, lease_held, continuation_notice, stored_turns, stopped_turns, fresh_thread_model, origin, resumed_in } =
            open;
        // Last ask wins: an earlier open finishing after a newer one was
        // asked for never steals focus or the send — its child is shut
        // down and nothing else is touched. The pending switch belongs to
        // the current open, so it stays set; no record, no row, no view.
        if !self.open_state.is_current_open(epoch) {
            crate::baaz_log!(
                "provider lane superseded provider={} session={session_id}",
                provider_id.as_str()
            );
            provider.shutdown();
            self.browser.update(cx, |browser, _| browser.agent.drop_untargeted_parcels());
            return;
        }
        // A waiting parcel's session just earned its id: key the parcel to
        // it before the view lands, so `activate` hands it over here — and
        // only here.
        self.browser.update(cx, |browser, _| browser.agent.key_pending_parcels(&session_id));
        self.load_menu_sources(std::path::PathBuf::from(workspace.clone()), cx);
        // The terminal relay's route lands here too: the ack's session id
        // is what the lane serves from now on — for Codex that is the
        // server-minted thread id, which no pre-registration could name.
        self.register_terminal_session(
            &session_id,
            std::path::PathBuf::from(workspace.clone()),
            provider_id.as_str(),
            cx,
        );
        let overlays = self.overlays.clone();
        let host = SessionHost {
            provider_id: provider_id.as_str().to_owned(),
            workspace: workspace.clone(),
            overlays,
            capture: self.capture.clone(),
            terminal_host: Some(self.terminal_host(cx)),
        };
        let view = cx.new(|cx| {
            SessionView::new_on_provider(session_id.clone(), provider, events, host, window, cx)
        });
        self.restore_picks(&view, &session_id, resumed_in, cx);
        if let Some(started_on) = fresh_thread_model {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, _| rt.note_fresh_thread(started_on)));
        }
        if let Some(origin) = &origin {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.show_branch_origin(origin, cx)));
        }
        // A disabled open lands readable with the quiet banner instead of
        // a live child: the view above rides the scripted lane, so there
        // is no child to hang up and nothing was ever sent.
        if self.open_state.pending_disabled_notice == Some(provider_id) {
            self.open_state.pending_disabled_notice = None;
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.show_disabled_notice(provider_id, cx)));
        }
        // Like the muse path: the session groups under the project it
        // started in, and the drafts map names it while it is unsent so a
        // repeated ⌘N reopens it instead of spawning another child. Only a
        // fresh open is a draft: a reopen or a fork lands a session that
        // already has a record, and naming it here made the next ⌘N
        // "reuse" whatever was clicked last — a handoff destination's row
        // reads zero turns, so it passed for unsent and ⌘N did nothing.
        // Every provider's established session has a record. Muse writes
        // its record from the list row before reopening.
        let fresh = origin.is_none() && !self.session_list.read(cx).provider_sessions.contains_key(&session_id);
        if fresh {
            self.open_state.name_draft(project.clone(), &session_id);
        }
        // Where the session runs: what a scripted check reads to prove a
        // project-less session never starts in `/`.
        crate::baaz_log!("provider lane workspace session={session_id} workspace={workspace}");
        self.record_provider_open(provider_id, &session_id, project, workspace, title, cx);
        // Baaz's own store held the history: it is shown at
        // once, and nothing pages. Otherwise a provider that pages its
        // history (Muse) attached without it: an existing session's turns
        // page in now.
        let from_store = stored_turns.is_some();
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, _| rt.stopped_turns = stopped_turns));
        if let Some(turns) = stored_turns {
            crate::baaz_log!("reopen from the transcript store: session={session_id} turns={}", turns.len());
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.load_stored_turns(turns, cx)));
        }
        if !fresh && !from_store && provider_id.has(provider::ProviderTrait::PagesHistory) {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.backfill_lane(cx)));
        }
        // Another window holds the session: it still opens, read-only under
        // the lease notice, with no dialog — the row stays selectable.
        if lease_held {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_lease_lost(crate::app::LEASE_NOTICE, cx)));
        }
        if let Some(notice) = continuation_notice {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.hold_agent_history(&notice, cx)));
        }
        // The swap that makes it the visible session: parks the outgoing
        // view, points the event subscription at the new one, focuses the
        // composer — everything `open` does for muse.
        self.activate(view, false, window, cx);
        // A handoff's destination lands here: the pack submits onto the
        // fresh view. Anything else leaves the pending handoff alone.
        self.land_handoff_destination(session_id.clone(), cx);
        // A reopened handoff destination renders its snapshot prefix (or
        // the fallback divider) above the replayed history. Fresh opens
        // have no links yet and pass through untouched.
        if let Some(view) = self.active.clone().filter(|view| view.read(cx).rt(cx).session_id == session_id) {
            self.attach_handoff_prefix(&view, cx);
        }
        // The scriptable check: a `--steps` run greps the log for this line
        // to prove the pick ended on a provider lane, not a muse session.
        // (`baaz_log!` already carries the `baaz: ` prefix; spelling it
        // here doubled it to `baaz: baaz:`.)
        crate::log::trace_mark("provider lane open");
        crate::log::trace_arm_first_frame();
        crate::baaz_log!(
            "provider lane open provider={} session={session_id}",
            provider_id.as_str()
        );
    }

    /// What a landed provider session leaves behind, wherever its view
    /// opened: the project it files under, and the local record with its
    /// (still empty) sidebar row.
    fn record_provider_open(
        &mut self,
        provider_id: ProviderId,
        session_id: &str,
        project: Option<String>,
        workspace: String,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = project.clone() {
            self.set_override(session_id, |meta| meta.project = Some(id.clone()), cx);
        }
        // The local record, for every provider: it routes the
        // next reopen through `reopen_provider` and holds Baaz's own facts
        // (turns, first prompt, handoff links). For Claude Code and Codex
        // it is also what brings the lane back after a restart — the
        // sidebar reads it, and the click reopens it. Written before the
        // row below is built, so the two never disagree.
        self.session_list.update(cx, |list, _| {
            crate::provider_sessions::upsert_open(
                &mut list.provider_sessions,
                &mut list.overrides,
                provider_id.as_str(),
                session_id,
                Some(workspace.clone()),
                project.clone(),
                title,
            )
        });
        self.persist_provider_sessions(cx);
        // A session in one of Baaz's worktrees: its row ties to the
        // worktree's, queued behind the record just written.
        self.link_worktree_session(provider_id, session_id, &workspace, cx);
        // A provider that lists its own sessions (Muse) owns their rows:
        // the record never builds one. Its row goes in now from what the
        // open knows — zero turns, so out of view until the first send
        // titles it — and no `session/list` round trip is spent on one row.
        if provider_id.has(provider::ProviderTrait::NativeSessionList) {
            self.ensure_listed_row(session_id, project, workspace, cx);
            return;
        }
        // No row with content yet: like a muse draft, the session earns
        // its row on the first send (`ProviderTurnAccepted`), titled from
        // the prompt — but the record above already exists, so a restart
        // before that still reopens it.
        self.merge_provider_rows(cx);
    }

    /// A local row for a session of a provider that lists its own
    /// sessions, when the list has not shown it yet: titled "New session",
    /// zero turns (so out of view until its first send), and not running —
    /// opened, not started; the first turn's start arms it. The list's own
    /// row replaces it when it arrives ([`sidebar::merge_session_list`]).
    pub(super) fn ensure_listed_row(&mut self, session_id: &str, project: Option<String>, workspace: String, cx: &mut gpui::App) {
        if self.session_list.read(cx).sessions.iter().any(|entry| entry.id == session_id) {
            return;
        }
        let mut row = sidebar::local_started_row(
            session_id,
            sidebar::UNNAMED.to_owned(),
            project,
            Some(workspace),
            crate::clock::now_local(),
        );
        row.running = false;
        self.session_list.update(cx, |list, _| list.sessions.push(row));
        self.invalidate_list(cx);
    }

    /// "New session" on a provider pick (Claude Code / Codex). A plain new
    /// session draws its view on the click, like a muse draft: the view
    /// opens under the open's request id with no provider attached, and
    /// the child is attached when `OpenSession` answers
    /// ([`Self::land_provider_draft`]) — measured, the Codex handshake
    /// alone took 0.3–1.7 s, and a `/` typed meanwhile was lost. Anything
    /// else keeps the round trip first ([`Self::open_on_provider`]): a
    /// switch holds its old view up until the replacement lands (Y2b), a
    /// pending handoff submits its pack on the landing, and the scripted
    /// and disabled lanes open synchronously anyway.
    pub(super) fn open_new_on_provider(
        &mut self,
        provider_id: ProviderId,
        project: Option<String>,
        workspace: String,
        switch: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_new_with_agent(provider_id, project, workspace, switch, None, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_new_with_agent(
        &mut self,
        provider_id: ProviderId,
        project: Option<String>,
        workspace: String,
        switch: Option<u64>,
        agent: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if agent.is_some() || provider_id == ProviderId::Acp {
            let agent = agent.or_else(|| crate::runtime::acp_agents()?.default_agent().map(|(agent, _)| agent.id().to_owned()));
            self.open_on_provider_in(provider_id, project, workspace, (None, agent), window, cx);
            return;
        }
        // A provider switch of an unsent draft draws its replacement on
        // the click too: `activate` closes the replaced draft in the same
        // update (Y2b) — its typed text moves across, its child is hung up
        // — so nothing of the old provider (placeholder, model chip,
        // banner) stays up while the new child answers.
        let switching = switch.is_some_and(|epoch| self.open_state.replaces_under(epoch));
        let early = (switching || (switch.is_none() && !self.open_state.is_replacing()))
            && self.handoff_state.pending.is_none()
            && !self.providers.lands_inline()
            && crate::provider_status::provider_enabled(provider_id);
        if !early {
            self.open_on_provider(provider_id, project, workspace, window, cx);
            return;
        }
        crate::log::boot_mark("new-draft-open");
        self.load_menu_sources(std::path::PathBuf::from(workspace.clone()), cx);
        let mode = self.provider_open_mode(provider_id, Some(&workspace), project.as_deref(), cx);
        // The request id is the view's id until the child answers: Claude
        // Code takes it as `--session-id`, so it stays; Codex mints a
        // thread id, and the landing renames everything keyed by this one
        // (see `rekey_session`). Registered with the terminal relay before
        // the open runs, like `open_on_provider` does.
        let request_id = provider::new_request_id();
        self.register_terminal_session(
            &request_id,
            std::path::PathBuf::from(workspace.clone()),
            provider_id.as_str(),
            cx,
        );
        self.browser.update(cx, |browser, _| browser.agent.key_pending_parcels(&request_id));
        let host = SessionHost {
            provider_id: provider_id.as_str().to_owned(),
            workspace: workspace.clone(),
            overlays: self.overlays.clone(),
            capture: self.capture.clone(),
            terminal_host: Some(self.terminal_host(cx)),
        };
        let view = cx.new(|cx| SessionView::new_provider_opening(request_id.clone(), mode, host, window, cx));
        // A switch carries the replaced draft's mode and effort; otherwise
        // the last effort picked on this provider is the level the first
        // turn asks for (a Claude Code draft never read
        // it). Then the last model picked for this provider is the model
        // the draft asks for — the chip names it and the open's landing
        // sends it (on Codex the open itself names it, at the thread's
        // start), so chip, menu check and child agree from the first
        // frame.
        let picks = self.session_list.read(cx).projects.picks(project.as_deref().and_then(|id| self.session_list.read(cx).projects.find(id)));
        // A restart on a model (`RestartOnModel`) carries the pick, which
        // stands over the remembered one.
        let carry = self.open_state.take_carry();
        let mut carried_model = None;
        if let Some((mode, effort, model)) = switch.and(carry) {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.carry_draft_settings(mode, effort, cx)));
            carried_model = model;
        } else if let Some(effort) = picks.effort_for(provider_id.as_str()).as_deref().and_then(projects::parse_effort) {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_initial_effort(Some(effort), cx)));
        }
        // A provider switch starts the new provider on
        // its own default — the old draft's chip never travels, and no pick
        // waits to be sent to a lane still starting. A restart on a model
        // (the same provider) carries its pick. A remembered pick that names
        // the provider's own default is no pick: a fresh thread already runs
        // it, and sending it timed out against a CLI still starting.
        let model = draft_start_model(provider_id, switch.is_some(), carried_model, || {
            self.start_model(provider_id, project.as_deref(), cx)
        });
        // On a provider whose thread takes its model at its start, the open
        // names it too ([`thread_start_model`]); noted first, so the pick
        // below queues like any other rather than restarting this draft.
        let start_model = thread_start_model(provider_id, model.clone());
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, _| {
            rt.note_fresh_thread(start_model.clone());
            rt.note_launch();
        }));
        if let Some(model) = model {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model(&model, cx)));
        }
        // The open asks for the mode the draft now stands on: a carried or
        // project Auto on a remembered model without it already fell back
        // to Ask above, and the child starts there rather than in Auto.
        let mode = view.read(cx).rt(cx).draft_settings().0;
        // Named before the swap, so `activate` reads the project's name
        // for the empty state off the drafts map (no row exists yet), and
        // a repeated ⌘N while the child is still answering reopens this
        // view instead of spawning a second child.
        self.open_state.name_draft(project.clone(), &request_id);
        self.activate(view, false, window, cx);
        // Scripted session verbs wait for the open (see `run_steps`), as
        // they wait for a muse draft's start.
        self.open_state.starts_in_flight.insert(request_id.clone());
        crate::log::boot_mark("new-draft-shown");
        crate::log::trace_mark("new-draft-shown");
        crate::log::trace_arm_first_frame();
        self.spawn_provider_open(provider_id, project, workspace, request_id, mode, start_model, cx);
    }

    /// The background half of a provider draft's open: run the provider's
    /// open off the UI thread, land it on the view keyed `request_id`
    /// wherever that view is ([`Self::land_provider_draft`]) or fail it, and
    /// fail it visibly past [`PROVIDER_OPEN_TIMEOUT`]. Shared by the centre's
    /// drafts and browser chats.
    // `model` joined the open's facts with the model-at-thread-start fix:
    // each is one of the open's own inputs, with no grouping that both
    // callers already hold.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn spawn_provider_open(
        &mut self,
        provider_id: ProviderId,
        project: Option<String>,
        workspace: String,
        request_id: String,
        mode: aui_protocol::PermissionMode,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let factory = self.providers.clone();
        let workspace_bg = workspace.clone();
        let opened = request_id.clone();
        let epoch = self.open_state.open_epoch();
        // Where Retry starts again when this open fails (the view is gone
        // by then): cloned before `work` moves the originals.
        let (retry_project, retry_workspace) = (project.clone(), workspace.clone());
        let (timed_project, timed_workspace) = (project.clone(), workspace.clone());
        let mut extras = self.open_extras(provider_id, mode, Some(&workspace), project.as_deref(), cx);
        extras.model = thread_start_model(provider_id, model);
        let cancelled = std::sync::Arc::clone(&self.open_state.provider_opens_cancelled);
        let work = move || {
            provider_open_work(factory, provider_id, opened, workspace_bg, extras, project, workspace, epoch, Some(cancelled))
        };
        let timed = request_id.clone();
        self.wire_call_in(cx, work, move |this, result, window, cx| match result {
            Ok(open) => {
                this.terminal_service.alias_session(&request_id, &open.session_id, cx);
                this.land_provider_draft(&request_id, open, window, cx);
            }
            Err(error) => {
                crate::baaz_log!("provider open failed ({}): {error}", provider_id.label());
                this.fail_provider_draft(&request_id, provider_id, error, retry_project, retry_workspace, cx);
            }
        });
        // A child that never answers must not leave the view opening
        // forever: past the timeout it fails, visibly, and a late answer
        // finds no opening view and is hung up (`land_provider_draft`).
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PROVIDER_OPEN_TIMEOUT).await;
            let _ = this.update(cx, |this, cx| {
                this.expire_provider_open(&timed, provider_id, timed_project, timed_workspace, cx)
            });
        });
        self.wire_tasks().push(task);
    }

    /// A provider draft's open outlived [`PROVIDER_OPEN_TIMEOUT`]: fail
    /// its view the way a refused open does, when it is still opening.
    pub(crate) fn expire_provider_open(
        &mut self,
        provisional: &str,
        provider_id: ProviderId,
        project: Option<String>,
        workspace: String,
        cx: &mut Context<Self>,
    ) {
        let opening = self.find_view(provisional, cx).is_some_and(|view| view.read(cx).rt(cx).is_starting());
        if !opening || !self.open_state.starts_in_flight.contains(provisional) {
            return;
        }
        crate::baaz_log!("provider open timed out ({}) session={provisional}", provider_id.label());
        let reason = format!("{} did not answer within {}s", provider_id.label(), PROVIDER_OPEN_TIMEOUT.as_secs());
        self.fail_provider_draft(
            provisional,
            provider_id,
            crate::app::OpenFailed::from(provider::ProviderError::Unavailable { reason }),
            project,
            workspace,
            cx,
        );
    }

    /// Forget everything kept under a provider draft's provisional id once
    /// its view is gone without landing (closed, replaced, evicted, or its
    /// open answered too late), through the one enumerator
    /// ([`Self::forget_sessions`]): among the rest the draft and unsent
    /// names — so ⌘N never reopens a dead view — the terminal provider, any
    /// per-session override a toggle persisted meanwhile, and what was sent
    /// or written under that id.
    pub(super) fn forget_provisional(&mut self, provisional: &str, cx: &mut Context<Self>) {
        self.forget_sessions(&[provisional.to_owned()], Leave::Delete, cx);
    }

    /// The child behind a provider draft answered: attach it to the view
    /// drawn on the click — wherever that view is now, active or parked —
    /// under the session's real id, record the session, then replay what
    /// the person did meanwhile (`start_landed`). The view is never
    /// re-activated: the person may have moved on. A draft that is gone (a
    /// provider switch replaced it) leaves its child to nobody, so the
    /// child is hung up.
    fn land_provider_draft(
        &mut self,
        provisional: &str,
        open: ProviderOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::log::boot_mark("provider open-reply early");
        let mut open = open;
        self.open_state.starts_in_flight.remove(provisional);
        // Baaz is quitting: every lane child was hung up, and one that
        // answers after the teardown is hung up too, never attached.
        if self.open_state.provider_opens_cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            open.provider.shutdown();
            return;
        }
        let Some(view) = self.find_view(provisional, cx).filter(|view| view.read(cx).rt(cx).is_starting()) else {
            crate::baaz_log!(
                "provider draft gone before its open landed provider={} session={}",
                open.provider_id.as_str(), open.session_id,
            );
            open.provider.shutdown();
            self.forget_provisional(provisional, cx);
            return;
        };
        let ProviderOpen { provider_id, provider, events, session_id, project, workspace, title, fresh_thread_model, .. } = open;
        let provider = std::sync::Arc::new(provider::ProviderConnection::new(provider));
        let open = OpenedDraft { provider_id, provider, events, session_id, project, workspace, title, fresh_thread_model };
        let rekey = self.rekey_session(provisional, &open.session_id, cx);
        self.register_terminal_session(
            &open.session_id,
            std::path::PathBuf::from(&open.workspace),
            open.provider_id.as_str(),
            cx,
        );
        if let Some(rekey) = rekey {
            view.read(cx).runtime().clone().update(cx, |rt, cx| {
                rt.own_opening_provider(open.provider.clone());
                rt.rename_opening(&open.session_id, cx);
            });
            self.wire_call_in(cx, move || rekey.wait().unwrap_or_default(), move |this, pictures, window, cx| {
                let view = this.find_view(&open.session_id, cx).filter(|current| current == &view && current.read(cx).rt(cx).is_starting());
                if let Some(view) = view.filter(|_| !this.open_state.provider_opens_cancelled.load(std::sync::atomic::Ordering::SeqCst)) {
                    this.finish_provider_draft(view, open, &pictures, window, cx);
                } else {
                    crate::wire::LaneReaper::for_app(cx).start([open.provider]);
                }
            });
        } else {
            self.finish_provider_draft(view, open, &[], window, cx);
        }
    }

    fn finish_provider_draft(
        &mut self,
        view: Entity<SessionView>,
        open: OpenedDraft,
        pictures: &[(std::path::PathBuf, std::path::PathBuf)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let OpenedDraft { provider_id, provider, events, session_id, project, workspace, title, fresh_thread_model } = open;
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.attach_provider(session_id.clone(), provider, events, pictures, cx)));
        // The model the thread started on: the draft noted the one it
        // asked for, and this is what the open carried.
        if let Some(started_on) = fresh_thread_model {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, _| rt.note_fresh_thread(started_on)));
        }
        // Recorded before the queue replays, so a send's acceptance finds
        // the record it titles.
        // Where the session runs: what a scripted check reads to prove a
        // project-less session never starts in `/`.
        crate::baaz_log!("provider lane workspace session={session_id} workspace={workspace}");
        self.record_provider_open(provider_id, &session_id, project, workspace, title, cx);
        view.update(cx, |view, cx| view.start_landed(window, cx));
        // The worktree toggle clicked while it opened.
        let runtime = view.read(cx).runtime().clone();
        self.move_queued_worktree(&session_id, runtime, cx);
        crate::log::trace_mark("provider lane open");
        crate::baaz_log!(
            "provider lane open provider={} session={session_id}",
            provider_id.as_str()
        );
    }

    /// A provider draft's open failed (its child died on its first breath,
    /// refused, or never answered). There is no session behind the draft,
    /// so the window lands on the typed failure view a failed open gets
    /// ([`LaunchFailure`]: the kind's sentence, the child's stderr, Retry,
    /// the kind's action, Providers…) instead of the draft under a red
    /// "did not start" banner with its send button stuck.
    /// The draft's words — typed, or queued on the open — ride Retry back
    /// into the new draft. A draft that is no longer the centre's (the
    /// person moved on) keeps the old quiet contract: its view says why,
    /// the sends go back in its composer. Either way the next "New
    /// session" starts fresh.
    fn fail_provider_draft(
        &mut self,
        provisional: &str,
        provider_id: ProviderId,
        failed: crate::app::OpenFailed,
        project: Option<String>,
        workspace: String,
        cx: &mut Context<Self>,
    ) {
        self.open_state.forget_opening(provisional);
        // A worktree move queued on it has no draft to move.
        let _ = self.take_queued_worktree(provisional);
        self.browser.update(cx, |browser, _| browser.agent.drop_untargeted_parcels());
        let reason = failed.error.to_string();
        let Some(view) = self.find_view(provisional, cx) else {
            cx.notify();
            return;
        };
        // The queued sends go back in the composer first, so the words read
        // from one place below.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.start_failed(reason.clone(), cx)));
        let centred = self.active.as_ref().is_some_and(|active| active.read(cx).rt(cx).session_id == provisional);
        if !centred {
            cx.notify();
            return;
        }
        let draft = view.read(cx).words_in_hand(cx);
        self.close_view(provisional, cx);
        self.resubscribe_live_views(cx);
        self.open_state.switch_pending = false;
        // A project folder that is gone is
        // the story, not a missing CLI.
        let kind = crate::provider_status::FailureKind::classify_in(provider_id, Some(&failed.error), &workspace);
        self.open_state.provider_open_error = Some(LaunchFailure {
            session_id: None,
            provider: provider_id,
            kind,
            message: reason,
            stderr_excerpt: failed.stderr,
            retry: ProviderOpenRetry::OpenNew { project, workspace, draft, agent: None },
        });
        cx.notify();
    }

    /// Move everything kept under a provider draft's provisional id onto
    /// the id its child minted (Codex's thread id) — the same walk as
    /// [`Self::forget_sessions`], the other way round. Live: the
    /// parked view's slot, the drafts and unsent names, the selection and
    /// reveal, a per-session override (the pane state a toggle wrote
    /// meanwhile), the layout's `lastSession`, the session's
    /// browser tabs (saved), the agent's current tab, a browser chat's used
    /// pages, tabs and their grants, the parcels and Done
    /// timers, the download notes waiting. On disk
    /// ([`baaz_core::sessions::rekey_session`]): the pictures sent while
    /// opening and their rows, the goal, branch, opened and task rows, the
    /// hand-off snapshot, the note and the memory mark. The tool service
    /// keeps both ids: the bridge still calls under the provisional one
    /// (`alias_session`). The opening view takes the new key as soon as the move is queued.
    pub(super) fn rekey_session(
        &mut self, old: &str, new: &str, cx: &mut Context<Self>,
    ) -> Option<crate::db::Reply<Vec<(std::path::PathBuf, std::path::PathBuf)>>> {
        if old == new { return None; }
        let provider = self.registry.find_runtime(self.active.as_ref(), old, cx).map(|rt| rt.read(cx).provider_key().to_owned()).unwrap_or_default();
        self.terminal_service.page_tools.rekey_pages(old, new);
        self.registry.rekey(old, new);
        self.remote_rekey(old, new, cx);
        // The drafts and unsent names, the selection, and a switch away
        // from this draft made while its child was still answering (its
        // marker and claim), all under the real id.
        self.open_state.rekey(old, new);
        if let Some((id, _)) = self.open_state.worktree_after_open.as_mut().filter(|(id, _)| id == old) {
            *id = new.to_owned();
        }
        // The session a relaunch resumes, staged under the
        // provisional id when the draft landed.
        self.rekey_last_session(old, new, cx);
        // The landing registers the real id; the provisional one goes.
        self.terminal_dock.update(cx, |dock, _| dock.forget_provider(old));
        // An armed reveal (and its wait for a row) follows the real id.
        self.sidebar_pane.update(cx, |pane, _| pane.rekey_reveal(old, new));
        if let Some(meta) = self.session_list.update(cx, |list, _| list.overrides.remove(old)) {
            self.session_list.update(cx, |list, _| list.overrides.insert(new.to_owned(), meta));
            crate::sessions::write(&self.session_list.read(cx).overrides);
            self.invalidate_list(cx);
        }
        // A browser chat's tabs re-bind (with their grants) first; then
        // every session tab, the agent's current tab, the chat's pages, the
        // parcels and the Done timers follow, and the tabs are saved.
        self.rekey_browser_chat_tabs(old, new, cx);
        self.browser.update(cx, |browser, cx| browser.rekey_session(old, new, cx));
        crate::download_notes::rekey(old, new);
        // On disk: what was sent while opening (pictures and paths), the
        // rows, the hand-off snapshot, the note and the memory mark. Before
        // the runtime takes the real id, which reloads what was sent.
        let pictures = baaz_core::sessions::queue_rekey_session(&provider, old, new);
        cx.notify();
        Some(pictures)
    }

    /// A provider open failed (Z4). With no switch to restore, the window
    /// lands on the failed open itself: the outgoing view parks exactly
    /// like a normal switch away (not closed, not lost), the selection
    /// names the failed session, and the centre shows the inline failure
    /// instead of a modal dialog over another session's transcript. Retry
    /// re-runs the open through the normal activation path.
    ///
    /// A provider SWITCH that fails keeps its old contract: the old view
    /// is restored with its chip and the reason dialogs (Y2b).
    fn fail_provider_open(
        &mut self,
        provider: ProviderId,
        failed: crate::app::OpenFailed,
        retry: ProviderOpenRetry,
        session_id: Option<String>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folder = match &retry {
            ProviderOpenRetry::OpenNew { workspace, .. } => workspace.clone(),
            ProviderOpenRetry::Reopen(record) => record.workspace.clone().unwrap_or_default(),
        };
        let kind = crate::provider_status::FailureKind::classify_in(provider, Some(&failed.error), &folder);
        let reason = failed.error.to_string();
        let stderr_excerpt = failed.stderr;
        if self.open_state.is_replacing() {
            self.abandon_switch(cx);
            self.fail_pending_handoff(reason.clone(), cx);
            self.set_dialog(
                cx,
                Dialog {
                    title: format!("Couldn't start {}", if provider == ProviderId::Acp { "the agent" } else { provider.label() }),
                    detail: reason,
                    kind: DialogKind::Error,
                    primary: "Dismiss",
                    action: DialogAction::Dismiss,
                    archive_target: None,
                },
            );
            return;
        }
        self.fail_pending_handoff(reason.clone(), cx);
        self.park_active(cx);
        self.resubscribe_live_views(cx);
        self.open_state.switch_pending = false;
        // A failed open lands no session: a parcel waiting on it has
        // nowhere to go.
        self.browser.update(cx, |browser, _| browser.agent.drop_untargeted_parcels());
        if let Some(id) = session_id.clone() {
            self.open_state.pending_id = Some(id.clone());
            self.restore_right_for_session(&id, cx);
        }
        self.open_state.provider_open_error =
            Some(LaunchFailure { session_id, provider, kind, message: reason, stderr_excerpt, retry });
        cx.notify();
    }

    /// Retry on the inline failure state re-runs the failed open. A
    /// success lands through the normal activation path (including the
    /// per-session right-pane restore `activate` performs); a failure
    /// replaces the standing error.
    pub(crate) fn retry_provider_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(failure) = self.open_state.provider_open_error.clone() else { return };
        match failure.retry {
            ProviderOpenRetry::Reopen(record) => self.reopen_provider(*record, window, cx),
            // A failed draft's words come back in the new draft, which
            // opens on the click like any New session (the draft path).
            ProviderOpenRetry::OpenNew { project, workspace, draft, agent: None } if !draft.is_empty() => {
                self.open_state.provider_open_error = None;
                self.open_new_on_provider(failure.provider, project, workspace, None, window, cx);
                if let Some(view) = self.active.clone().filter(|view| view.read(cx).rt(cx).is_starting()) {
                    view.update(cx, |view, cx| view.set_draft(draft, window, cx));
                }
            }
            ProviderOpenRetry::OpenNew { project, workspace, agent, .. } => {
                self.open_on_provider_in(failure.provider, project, workspace, (None, agent), window, cx)
            }
        }
    }

    /// Reopen a stored provider session after a restart: connect a fresh
    /// child through the factory and `ResumeSession` it there, then land
    /// it like any lane open. The adapter replays the transcript's deltas
    /// (Claude Code its `~/.claude` jsonl, Codex its thread), which the
    /// lane folds into the view — except a record with no settled turns,
    /// which holds no history anywhere: it opens fresh and the stale
    /// record leaves with it. A refusal lands inline on the clicked
    /// session (see [`Self::fail_provider_open`]) — never a silent muse
    /// fallback, never a fresh empty session under the old id.
    pub(crate) fn reopen_provider(
        &mut self,
        record: crate::provider_sessions::ProviderSessionRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // One lane per session id, in
        // every build. A session already live in this window — in the
        // centre, parked, or a worker — is shown, never resumed a second
        // time. That covers every caller: a click, the inline failure's
        // Retry (which failed identically against the live writer), and
        // anything else that reaches here with a live id.
        if self.active.as_ref().is_some_and(|view| view.read(cx).rt(cx).session_id == record.session_id) {
            crate::baaz_log!("reopen of the live session {} re-selects it", record.session_id);
            self.open_state.provider_open_error = None;
            self.reselect_active(&record.session_id, true, cx);
            return;
        }
        if let Some(view) = self.cache_take(&record.session_id, window, cx) {
            crate::baaz_log!("reopen of the parked session {} activates its lane", record.session_id);
            self.open_state.provider_open_error = None;
            self.activate(view, true, window, cx);
            return;
        }
        // A reopen is an ask like any other: it joins the last-wins epoch
        // so a newer open is never stolen by its late finish.
        let epoch = self.open_state.begin_open();
        // The old view's composer keeps no keystrokes while hidden —
        // consume the focus arm at the click (the landing view arms its own
        // through `activate`, and the settle drops any arm raised
        // mid-switch), so typing lands nowhere until the destination opens.
        self.window_sync.focus_composer = false;
        // A record naming no provider this build knows is refused — never
        // reopened as some other provider.
        let Some(provider_id) = ProviderId::parse_known(&record.provider) else {
            crate::baaz_log!("provider reopen refused: unknown provider {:?}", record.provider);
            self.abandon_switch(cx);
            self.set_dialog(
                cx,
                Dialog {
                    title: "Couldn't reopen session".into(),
                    detail: format!("Unknown provider {:?}", record.provider),
                    kind: DialogKind::Error,
                    primary: "Dismiss",
                    action: DialogAction::Dismiss,
                    archive_target: None,
                },
            );
            return;
        };
        // An untouched draft — a record with no settled turns and no
        // prompt ever sent — holds no history anywhere: resuming it would
        // replay nothing, so it opens fresh instead, and the stale record
        // leaves with it so the sidebar never accumulates dead rows. (A
        // record whose only turn was cut off carries `firstPrompt` with
        // `turns == 0`: that prompt must resume, not be dropped.) A
        // session its provider lists counts as untouched only when its
        // list row says so: a record written with no row to read (boot
        // `--session` before the list) never drops a real session.
        // The record's project and title are the session row's own facts.
        let (stored_project, stored_title) = self
            .session_list.read(cx).overrides
            .get(&record.session_id)
            .map(|meta| (meta.project.clone(), meta.provider_title.clone()))
            .unwrap_or_default();
        if provider_id != ProviderId::Acp && self.record_holds_no_history(&record, cx) {
            crate::baaz_log!(
                "provider reopen: {} has no turns, opening fresh",
                record.session_id
            );
            self.session_list.update(cx, |list, _| crate::provider_sessions::remove(&mut list.provider_sessions, &record.session_id));
            self.persist_provider_sessions(cx);
            self.merge_provider_rows(cx);
            let workspace = record.workspace.clone().unwrap_or_else(|| self.unfiled_workspace());
            self.open_on_provider(provider_id, stored_project, workspace, window, cx);
            return;
        }
        // The right pane stays neutral at the click — it describes
        // neither session until the open lands. Restoring the
        // destination's pane here would apply its files state onto the
        // previous session's project root (`right_project` still reads
        // the previous session) while the previous session's webview
        // draws under the loading centre. The previous view stays in
        // `active` (unparked, draft intact) until `finish_provider_open`
        // parks it and restores the destination's pane there, or
        // `fail_provider_open` parks it onto the inline failure, or the
        // switch is cancelled and the previous pane is restored as it
        // was; only the rendered centre moves now.
        // A disabled provider reopens with no child either: the scripted
        // stand-in's resume below replays the stored transcript read-only,
        // and the landing view wears the quiet banner. On the window's
        // scripted stand-in (`--no-connect` / `--replay`) the stand-in
        // answers `OpenSession` but no resume — the reopen still goes
        // through `ResumeSession`, the same work as a live one, so the
        // failure is the honest one.
        let factory = self.lane_factory(provider_id);
        let inline = factory.lands_inline();
        // A provider whose sessions share one child: the window starts it
        // now, and the factory below waits while it comes up.
        self.ensure_provider_started(provider_id, cx);
        let workspace = record.workspace.clone().unwrap_or_else(|| self.workspace(cx));
        // The terminal relay's route: the resumed session's bridge answers
        // for the stored id, so it is (re-)registered BEFORE the resume
        // runs — refreshing the root it drives — unless the shared child
        // refused the resume's bridge once this run (the hub's memo).
        if !self.resume_bridge_refused(provider_id) {
            self.register_terminal_session(
                &record.session_id,
                std::path::PathBuf::from(workspace.clone()),
                record.provider.as_str(),
                cx,
            );
        }
        // What Retry re-runs when this reopen fails: cloned up front,
        // because `work` below borrows the record into the background.
        let retry_reopen = ProviderOpenRetry::Reopen(Box::new(record.clone()));
        let retry_id = record.session_id.clone();
        let muse_stamp = self.session_list.read(cx).index.get(&record.session_id).and_then(|entry| entry.updated_at_us);
        let mode = self.kept_mode(&record.session_id, provider_id, Some(&workspace), stored_project.as_deref(), cx);
        let work = move || -> Result<ProviderOpen, crate::app::OpenFailed> {
            crate::import::set_resume_home(&record);
            let state = crate::store::support_dir();
            let offline = |notice: String| {
                let lane = provider::ReadOnly::new(baaz_core::handoff::wire_provider(provider_id), notice.clone());
                let (provider, events) = conn::gate_quiet(provider::Provider::new(lane));
                ProviderOpen {
                    provider_id, provider, events, session_id: record.session_id.clone(),
                    project: stored_project.clone(), workspace: workspace.clone(), title: stored_title.clone(),
                    epoch, lease_held: false, continuation_notice: Some(notice),
                    stored_turns: crate::transcripts::kept_acp(&state, &record.session_id),
                    stopped_turns: Vec::new(), fresh_thread_model: None,
                    origin: recorded_origin(&state, &record.session_id), resumed_in: None,
                }
            };
            let provider = match factory.open_existing(provider_id, &record.session_id) {
                Ok(provider) => provider,
                Err(error) if provider_id == ProviderId::Acp && matches!(
                    error.hint(), provider::RefusalHint::HistoryMissing | provider::RefusalHint::NotInstalled
                ) => return Ok(offline(format!("This session needs its agent to continue. {error}"))),
                Err(error) => return Err(error.into()),
            };
            crate::log::trace_mark("reopen adapter connected");
            #[cfg(not(all(test, feature = "probe")))]
            let (provider, events) = conn::gate(provider);
            // Two refusals still land the lane (docs/70 §4), for any
            // adapter that raises them: a stale history the resume
            // already regenerated pages in anyway, and a session
            // another window holds opens read-only under the lease
            // notice. Any other refusal fails the reopen.
            // A worktree session's child gets its variables back after
            // a restart, as its open gave them.
            let env = record
                .workspace
                .as_deref()
                .map(|folder| baaz_core::worktrees::env_for_folder(&state, std::path::Path::new(folder)))
                .unwrap_or_default();
            // Baaz's own store first: a fresh copy is
            // shown as it is and the provider resumes without history.
            let stored_turns = crate::transcripts::kept_if_fresh(&state, &record.provider, &record.session_id, muse_stamp);
            let stopped_turns = match stored_turns {
                Some(_) => Vec::new(),
                None => crate::transcripts::stopped_turns(&state, &record.provider, &record.session_id),
            };
            crate::log::trace_mark(if stored_turns.is_some() { "reopen from store" } else { "reopen from provider" });
            let kept_fork = kept_fork(&record.session_id);
            let (session_id, lease_held) =
                match crate::provider_sessions::send_resume(&provider, &record, &provider::new_request_id(), Some(mode), env, stored_turns.is_some(), kept_fork) {
                    Ok(session_id) => (session_id, false),
                    Err(error) if error.hint() == provider::RefusalHint::StaleHistory => {
                        crate::baaz_log!("resume of {} hit a stale history ({error}); paging anyway", record.session_id);
                        (record.session_id.clone(), false)
                    }
                    Err(error) if error.hint() == provider::RefusalHint::HeldElsewhere => {
                        crate::baaz_log!("resume of {} rejected ({error}); lease notice on the view", record.session_id);
                        (record.session_id.clone(), true)
                    }
                    Err(error) if provider_id == ProviderId::Acp && error.capability() == Some("resume-session") => {
                        return Ok(offline("This agent cannot continue a saved session.".into()));
                    }
                    Err(error) if provider_id == ProviderId::Acp && error.hint() == provider::RefusalHint::HistoryMissing => {
                        return Ok(offline(error.to_string()));
                    }
                    // The child goes with the provider: its stderr
                    // travels with the refusal (docs/71 §3).
                    Err(error) => return Err(crate::app::OpenFailed { error, stderr: provider.stderr_tail() }),
                };
            crate::log::trace_mark("reopen resume acked");
            // Tests drain after the resume, synchronously on the test
            // executor: the replayed deltas are buffered before the lane
            // starts, with no forwarding thread.
            #[cfg(feature = "probe")]
            #[cfg(test)]
            let (provider, events) = conn::gate_sync(provider);
            Ok(ProviderOpen {
                provider_id,
                provider,
                events,
                session_id,
                project: stored_project.clone(),
                workspace: record.workspace.clone().unwrap_or(workspace),
                title: stored_title.clone(),
                epoch,
                lease_held,
                continuation_notice: None,
                stored_turns,
                stopped_turns,
                fresh_thread_model: None,
                origin: recorded_origin(&state, &record.session_id),
                resumed_in: (!lease_held).then_some(mode),
            })
        };
        self.run_open(inline, work, move |this, result, window, cx| {
            match result {
            Ok(open) => {
                // The bridge was spawned under the stored id; if the resume
                // answered another, the agent's tools must still reach this
                // session's browser and terminal.
                if open.session_id != retry_id {
                    this.terminal_service.alias_session(&retry_id, &open.session_id, cx);
                }
                this.finish_provider_open(open, window, cx);
            }
            Err(error) => {
                if !this.open_state.is_current_open(epoch) {
                    crate::baaz_log!(
                        "provider resume failed for a stale ask ({}): {error}",
                        provider_id.label()
                    );
                    return;
                }
                crate::baaz_log!("provider resume failed ({}): {error}", provider_id.label());
                this.fail_provider_open(
                    provider_id,
                    error,
                    retry_reopen,
                    Some(retry_id),
                    window,
                    cx,
                );
            }
            }
        }, window, cx);
    }

    /// Forget a provider session for good: the record, its row and its
    /// views leave together. Dropping a view hangs its child up (see
    /// `SessionRuntime::drop`), so deleting the open or parked session also
    /// shuts the child down — no orphaned `claude` / `codex` process.
    /// muse sessions never reach here: their list is the server's, and
    /// Baaz only ever hides or archives them.
    ///
    /// Everything else goes through the one enumerator,
    /// [`Self::forget_sessions`]: what the window holds live for it, and
    /// what Baaz kept on disk (D-8), off the UI thread. A transcript the
    /// provider wrote in Baaz's own home is never removed silently: the
    /// person is asked whether to move it to the Trash
    /// ([`Self::offer_transcript_trash`]).
    pub(crate) fn delete_provider_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if self.active.as_ref().is_some_and(|view| view.read(cx).rt(cx).session_id == session_id) {
            self.active = None;
        }
        // Nor does the header or the selection keep naming it.
        if self.open_state.pending_id.as_deref() == Some(session_id) {
            self.open_state.pending_id = None;
        }
        // A deleted session takes its inline open failure with it (Z4), so
        // Retry cannot resurrect what was just forgotten.
        if self
            .open_state.provider_open_error
            .as_ref()
            .is_some_and(|failure| failure.session_id.as_deref() == Some(session_id))
        {
            self.open_state.provider_open_error = None;
        }
        self.forget_sessions(&[session_id.to_owned()], Leave::Delete, cx);
    }

    /// Ask whether a forgotten session's transcript, still in Baaz's own
    /// home for its provider, should go to the Trash. Nothing moves without
    /// the person's yes ([`Self::trash_transcript`]); closing the dialog any
    /// other way keeps the files.
    pub(crate) fn offer_transcript_trash(&mut self, transcript: Vec<std::path::PathBuf>, cx: &mut Context<Self>) {
        if transcript.is_empty() {
            return;
        }
        let paths: Vec<String> = transcript.iter().map(|path| path.to_string_lossy().into_owned()).collect();
        self.set_dialog(
            cx,
            crate::overlays::Dialog {
                title: "Move its transcript to the Trash?".into(),
                detail: "The session is gone from Baaz. Its transcript is still in Baaz's folder. \
                    You can restore it from the Trash."
                    .into(),
                kind: aui::overlay::DialogKind::Warning,
                primary: "Move to Trash",
                action: crate::overlays::DialogAction::TrashTranscript,
                archive_target: Some(paths.join("\n")),
            },
        );
    }

    /// The Trash dialog's yes: each of the transcript's files moves to the
    /// Trash — never deleted, and only what [`crate::sessions::forget_plan`]
    /// would still offer for it (a path that left Baaz's home, or was
    /// replaced by a link, stays).
    pub(crate) fn trash_transcript(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        let Some(target) = target else { return };
        let state_dir = crate::store::support_dir();
        let homes = self.providers.managed_transcript_homes(&state_dir);
        let mut failed = None;
        for path in target.lines().map(std::path::PathBuf::from) {
            let inside = homes.iter().any(|home| path.starts_with(home));
            let real = std::fs::symlink_metadata(&path).is_ok_and(|meta| !meta.file_type().is_symlink());
            if !inside || !real {
                continue;
            }
            if let Err(error) = crate::skills::move_to_trash_dir(&path, &crate::skills::trash_dir()) {
                failed = Some(error);
            }
        }
        if let Some(error) = failed {
            self.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't move the transcript", error, cx));
        }
    }

    /// Open a fork minted by `ForkSession` as a new provider-lane view on
    /// the same provider: connect a fresh child through the factory and
    /// resume the fork there, then land it like any lane open. A refused
    /// resume dialogs with the reason and opens nothing — never a silent
    /// muse fallback, never the source session.
    pub(crate) fn open_forked_on_provider(
        &mut self,
        provider_id: ProviderId,
        session_id: String,
        workspace: String,
        origin: crate::session::ForkOrigin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A fork lands in its source's project, named
        // from the source — never from the next message — and says where it
        // came from on its first row.
        let source_project = self.session_list.read(cx).overrides.get(&origin.source).and_then(|meta| meta.project.clone());
        let source_title = {
            let list = self.session_list.read(cx);
            list.overrides
                .get(&origin.source)
                .and_then(|meta| meta.name.clone())
                .or_else(|| list.sessions.iter().find(|entry| entry.id == origin.source).map(|entry| entry.label.clone()))
                .filter(|label| !label.trim().is_empty())
        };
        // A fork while a provider switch is pending cancels it; the fork
        // then opens normally instead of landing into the switch's marker.
        self.cancel_pending_switch(cx);
        // One lane per id here too — a fork id already live in
        // this window is shown, never resumed into a second lane.
        if self.active.as_ref().is_some_and(|view| view.read(cx).rt(cx).session_id == session_id) {
            self.reselect_active(&session_id, true, cx);
            return;
        }
        if let Some(view) = self.cache_take(&session_id, window, cx) {
            self.activate(view, true, window, cx);
            return;
        }
        self.load_menu_sources(std::path::PathBuf::from(workspace.clone()), cx);
        // A fork is an ask like any other: it joins the last-wins epoch.
        let epoch = self.open_state.begin_open();
        // A branch opens in its source's mode.
        let live = self.registry.find_runtime(self.active.as_ref(), &origin.source, cx).and_then(|source| source.read(cx).chosen_mode());
        let mode = live
            .filter(|_| self.args.approval_mode.is_none())
            .unwrap_or_else(|| self.kept_mode(&origin.source, provider_id, Some(&workspace), None, cx));
        // On the scripted stand-in (`--no-connect` / `--replay`) the
        // stand-in answers `OpenSession` but no resume — the fork still
        // goes through `ResumeSession`, the same work as a live one, so the
        // failure is the honest one.
        let factory = self.providers.clone();
        let inline = factory.lands_inline();
        let workspace_bg = workspace.clone();
        // The terminal relay's route: the fork's bridge answers for the
        // fork-minted id, registered BEFORE the resume runs.
        self.register_terminal_session(
            &session_id,
            std::path::PathBuf::from(workspace.clone()),
            provider_id.as_str(),
            cx,
        );
        let registered = session_id.clone();
        let mut landing = origin.clone();
        let work = move || -> Result<ProviderOpen, provider::ProviderError> {
            // docs/93: a Claude fork runs on its source's account, whose
            // folder holds the transcript it forks.
            let claude = provider_id == ProviderId::ClaudeCode;
            let provider = if claude { factory.open_existing(provider_id, &session_id)? } else { factory.open(provider_id)? };
            #[cfg(not(all(test, feature = "probe")))]
            let (provider, events) = conn::gate(provider);
            let ack = provider.send(provider::Command::ResumeSession {
                fork: landing.prepared.take(),
                request_id: provider::new_request_id(),
                session_id: session_id.clone(),
                cursor: None,
                metadata_only: false,
                mode: Some(mode),
                workspace: Some(workspace_bg.clone()),
                env: baaz_core::worktrees::env_for_folder(&crate::store::support_dir(), std::path::Path::new(&workspace_bg)),
            })?;
            // Tests drain after the resume, synchronously on the test
            // executor: no forwarding thread wakes the lane task.
            #[cfg(feature = "probe")]
            #[cfg(test)]
            let (provider, events) = conn::gate_sync(provider);
            if let (true, provider::Ack::Session { session_id: fork, .. }) = (claude, &ack) {
                let (source, fork) = (session_id.clone(), fork.clone());
                crate::db::call(crate::db::path(), move |db| baaz_core::claude_accounts::inherit(&db.conn, &source, &fork));
            }
            match ack {
                provider::Ack::Session { session_id, title, .. } => Ok(ProviderOpen {
                    provider_id,
                    provider,
                    events,
                    session_id,
                    project: source_project,
                    workspace: workspace_bg,
                    title,
                    epoch,
                    lease_held: false, continuation_notice: None,
                    // The answers its source showed that the provider's
                    // fork leaves out (an interrupted or steered turn's):
                    // the branch's history takes them back where its cut
                    // still holds what each followed.
                    stored_turns: None,
                    stopped_turns: crate::transcripts::stopped_turns(&crate::store::support_dir(), provider_id.as_str(), &landing.source),
                    fresh_thread_model: None,
                    origin: Some(landing),
                    resumed_in: Some(mode),
                }),
                other => Err(provider::ProviderError::Rejected {
                    reason: format!("ResumeSession answered {other:?} instead of a session"),
                }),
            }
        };
        self.run_open(inline, work, move |this, result, window, cx| match result {
            Ok(open) => {
                // As on a reopen: a resume that answers another id keeps
                // the fork's bridge reaching this session.
                if open.session_id != registered {
                    this.terminal_service.alias_session(&registered, &open.session_id, cx);
                }
                // A Muse fork's bridge rode `session/fork`
                // naming the command's id, before Muse minted the fork's.
                if origin.request_id != open.session_id {
                    this.terminal_service.alias_session(&origin.request_id, &open.session_id, cx);
                }
                let branch = open.session_id.clone();
                let source = this.registry.find_runtime(this.active.as_ref(), &origin.source, cx);
                let source_folder = source.as_ref().map(|source| source.read(cx).workspace_path().to_owned());
                // A-038: an Edit's branch takes the edited message back into
                // its composer, words and attachments, read from the source.
                let edit_draft = origin
                    .message
                    .as_deref()
                    .filter(|_| origin.edit)
                    .and_then(|message| source.as_ref().and_then(|source| source.read(cx).edit_draft(message)));
                if let Some(from) = source_folder.filter(|from| !from.is_empty() && *from != open.workspace) {
                    crate::download_notes::push(&branch, crate::branches::branch_folder_note(&from, &open.workspace));
                }
                this.finish_provider_open(open, window, cx);
                if let Some(message) = &origin.message {
                    this.branched(&branch, &origin.source, message, origin.prepared.clone(), cx);
                }
                if let Some(title) = &source_title {
                    let name = {
                        let list = this.session_list.read(cx);
                        branch_name(title, |name| list.overrides.values().any(|meta| meta.name.as_deref() == Some(name)))
                    };
                    this.set_override(&branch, |meta| meta.name = Some(name.clone()), cx);
                }
                if let Some(view) = this.active.clone().filter(|view| view.read(cx).rt(cx).session_id == branch) {
                    view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| {
                        rt.carry_branch_picks(&origin, cx);
                        if let Some(draft) = edit_draft {
                            rt.restore_edit(draft, cx);
                        }
                    }));
                    let runtime = view.read(cx).runtime().clone();
                    this.keep_picks(&runtime, Some(mode), cx);
                }
            }
            Err(error) => {
                if !this.open_state.is_current_open(epoch) {
                    crate::baaz_log!(
                        "provider fork resume failed for a stale ask ({}): {error}",
                        provider_id.label()
                    );
                    return;
                }
                crate::baaz_log!("provider fork resume failed ({}): {error}", provider_id.label());
                this.abandon_switch(cx);
                this.set_dialog(
                    cx,
                    Dialog {
                        title: format!("Couldn't start {}", provider_id.label()),
                        detail: error.to_string(),
                        kind: DialogKind::Error,
                        primary: "Dismiss",
                        action: DialogAction::Dismiss,
                        archive_target: None,
                    },
                );
            }
        }, window, cx);
    }
}

#[cfg(all(test, feature = "probe"))]
mod migration_tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

    struct ReapProbe {
        scripted: provider::scripted::ScriptedProvider,
        reaped: Arc<AtomicBool>,
    }

    impl provider::ProviderAdapter for ReapProbe {
        fn id(&self) -> provider::ProviderId { provider::ProviderAdapter::id(&self.scripted) }

        fn connect(&mut self, info: &provider::ConnectInfo) -> Result<provider::Handshake, provider::ProviderError> {
            provider::ProviderAdapter::connect(&mut self.scripted, info)
        }

        fn capabilities(&self) -> provider::CapabilitySet { provider::ProviderAdapter::capabilities(&self.scripted) }

        fn dispatch(&self, command: provider::Command) -> Result<provider::Ack, provider::ProviderError> {
            provider::ProviderAdapter::dispatch(&self.scripted, command)
        }

        fn events(&self) -> crossbeam_channel::Receiver<provider::ProviderEvent> { provider::ProviderAdapter::events(&self.scripted) }

        fn shutdown(&self) { self.reaped.store(true, Ordering::SeqCst); }
    }

    fn check_migrating_draft(cx: &mut gpui::TestAppContext, quit: bool) {
        let state = crate::test_support::hermetic_state(if quit { "quit-during-rekey" } else { "deferred-rekey-wait" });
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = crate::test_support::boot_harness(vc, &state.2);
        vc.run_until_parked();
        let executor = vc.executor().clone();
        let reaped = Arc::new(AtomicBool::new(false));
        baaz_core::db::set_wait_check(Some(Box::new(move || {
            assert!(!executor.is_main_thread(), "the minted-id rename waited on the foreground executor");
        })));
        vc.update(|window, cx| baaz.update(cx, |harness, cx| {
            let workspace = state.2.to_string_lossy().into_owned();
            let host = SessionHost {
                provider_id: "codex".into(), workspace: workspace.clone(),
                overlays: harness.overlays.clone(), capture: harness.capture.clone(), terminal_host: None,
            };
            let view = cx.new(|cx| SessionView::new_provider_opening(
                "provisional".into(), aui_protocol::PermissionMode::OnRequest, host, window, cx,
            ));
            harness.active = Some(view.clone());
            let (_tx, events) = futures::channel::mpsc::unbounded();
            let minted = if quit { "minted-quit" } else { "minted-deferred" };
            let open = ProviderOpen {
                provider_id: ProviderId::Codex, provider: provider::Provider::new(ReapProbe {
                    scripted: provider::scripted::ScriptedProvider::new(), reaped: reaped.clone(),
                }), events, session_id: minted.into(), project: None, workspace,
                title: None, epoch: 0, lease_held: false, continuation_notice: None, stored_turns: None, stopped_turns: Vec::new(),
                fresh_thread_model: None, origin: None, resumed_in: None,
            };
            harness.land_provider_draft("provisional", open, window, cx);
            assert_eq!(view.read(cx).rt(cx).session_id, minted);
            assert!(view.read(cx).rt(cx).is_starting(), "the rename's completion is still deferred");
            if quit {
                harness.open_state.provider_opens_cancelled.store(true, Ordering::SeqCst);
                harness.registry.shutdown_all(harness.active.as_ref(), cx);
                assert!(reaped.load(Ordering::SeqCst), "quit missed the child waiting for migration");
            }
        }));
        vc.run_until_parked();
        baaz_core::db::set_wait_check(None);
        if !quit {
            vc.update(|_, cx| assert!(!baaz.read(cx).active.as_ref().unwrap().read(cx).rt(cx).is_starting()));
        }
        crate::db::flush();
        crate::test_support::restore_state(state);
    }

    #[gpui::test]
    fn provider_draft_rename_waits_off_the_foreground(cx: &mut gpui::TestAppContext) {
        check_migrating_draft(cx, false);
    }

    #[gpui::test]
    fn quit_reaps_a_provider_draft_waiting_for_its_migration(cx: &mut gpui::TestAppContext) {
        check_migrating_draft(cx, true);
    }
}

/// The fork a branch opened as, when it kept one (A-018): what its reopen
/// falls back to while the provider has nothing saved for it. Blocking (it
/// waits on the database writer): only from an open's background work.
fn kept_fork(session: &str) -> Option<provider::ForkSource> {
    let session = session.to_owned();
    crate::db::read(crate::db::path(), move |db| baaz_core::db::branches::fork_of(&db.conn, &session).ok().flatten()).flatten()
}
