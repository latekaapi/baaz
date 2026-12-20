use super::*;

impl SessionRuntime {
    /// The last view cursor the fold observed, which is what a reconnect's
    /// `session/resume` needs.
    pub fn last_cursor(&self) -> Option<String> {
        Some(self.store.side().cursor.clone()).filter(|c| !c.is_empty())
    }

    /// Which registry entry this session was created on, read off the id
    /// the host fixed at construction. One field, one truth: there is no
    /// second copy to disagree with and no setter to change lanes live —
    /// a session is served by exactly one lane (see `crate::providers`).
    ///
    /// Every host names a registered provider — its key or a route it
    /// declares: boot refuses an unknown `--provider`, stored records are
    /// read strictly, and the app mints the id from a [`ProviderId`]
    /// everywhere else — so an id no provider answers to is a bug here,
    /// never a reason to run the session on some other provider.
    pub fn provider_kind(&self) -> ProviderId {
        ProviderId::resolve(&self.provider_id).unwrap_or_else(|error| panic!("a session host names no registered provider: {error}"))
    }

    /// The bubble text for an echoed provider user turn: a submit waiting
    /// for this echo is kept under the turn now, in the database too; else
    /// what was kept for this turn or inherited from its branch source.
    pub(crate) fn display_override_for(&mut self, turn_id: &str, text: &str) -> Option<String> {
        if let Some(at) = self.turn.pending_displays.iter().position(|(full, display)| full == text || display == text) {
            let (full, display) = self.turn.pending_displays.remove(at);
            self.turn.display_overrides.by_turn.insert(turn_id.to_owned(), display.clone());
            let (provider, session_id, turn_id, kept) =
                (self.provider_id.clone(), self.session_id.clone(), turn_id.to_owned(), display.clone());
            crate::db::run(crate::db::path(), move |db| {
                if let Err(error) = crate::db::turns::note_display(&db.conn, &provider, &session_id, &turn_id, &full, &kept) {
                    crate::baaz_log!("db: bubble text not kept ({error})");
                }
            });
            return Some(display);
        }
        self.turn.stored_display(turn_id, text).cloned()
    }

    /// Whether this session has sent anything yet: folded turns, or a turn
    /// in flight (submitted with no `turn/started` yet, or the server says
    /// it runs). A turn in flight counts as turns — the lane is already
    /// committed — so the provider menu offers "New session on X" rather
    /// than a swap from the moment of send.
    pub fn has_turns(&self) -> bool {
        if self.turn.busy() {
            return true;
        }
        self.session().is_some_and(|session| !session.turns.is_empty())
    }

    /// The steer-into-a-running-turn control's gate: `Some(reason)` means
    /// the control shows disabled with that reason, never present-and-broken.
    pub fn steer_gate(&self) -> Option<String> {
        self.capability_gate(provider::Capability::SteerTurn)
    }

    /// The stop/cancel control's gate, same contract as [`Self::steer_gate`].
    pub fn turn_gate(&self) -> Option<String> {
        self.capability_gate(provider::Capability::TurnControl)
    }

    /// The folder this session runs in, for tests outside this module.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn workspace_for_tests(&self) -> &str {
        &self.workspace
    }

    /// Make the transcript live for tests outside this module, as a lane's
    /// install does.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn make_live_for_tests(&mut self, agent: aui_protocol::Provider) {
        self.store.ensure_live(agent, String::new(), self.workspace.clone());
    }

    /// ACP lanes learn what they offer from the connected agent.
    pub(crate) fn offers(&self, capability: provider::Capability) -> bool {
        let id = self.provider_kind();
        if id == ProviderId::Acp && !self.replay {
            if let Some(lane) = self.lane_provider() {
                return lane.capabilities().state(capability).allows_attempt();
            }
        }
        crate::providers::offers(id, capability)
    }

    fn capability_gate(&self, capability: provider::Capability) -> Option<String> {
        (!self.offers(capability)).then(|| crate::providers::not_available(self.provider_kind()))
    }

    /// Keep the session readable and hold sends while its agent cannot continue it.
    pub(crate) fn hold_agent_history(&mut self, notice: &str, cx: &mut Context<Self>) {
        self.read_only = true;
        self.set_lease_lost(notice, cx);
    }

    /// The question-answer control's gate, same contract as [`Self::steer_gate`].
    pub fn questions_gate(&self) -> Option<String> {
        self.capability_gate(provider::Capability::Questions)
    }

    /// The session's effective model id: the wire spelling, never display.
    /// The provider lane's pick wins while it stands: no server echo flows
    /// back into this fold for those sessions, so the id reads the
    /// recorded pick rather than going stale. On a provider lane the
    /// catalog's active row counts too — a fresh Codex open flags its
    /// effective model there, with no pick yet — then the session's own
    /// history (a reopen names the model it ran on), then the catalog's
    /// default row — then empty, so no `--model` flag is implied: a model
    /// only the person's setup names lives in [`Self::chip_model_id`], never
    /// here. The muse
    /// lane reads the live fold and session first, then the same catalog
    /// the picker lists (active row, the session's own history, default
    /// row): a reopened session whose fold names no model still resolves
    /// its model instead of wearing the provider id. Only with nothing
    /// known at all does it fall back to the provider id, exactly as it
    /// always did.
    pub(crate) fn model_id(&self) -> String {
        self.picks.model_id(&self.store, self.provider_kind(), &self.provider_id)
    }

    /// The model the chip names and the menu checks: [`Self::model_id`],
    /// except a Claude Code session that reads the CLI's default (or nothing
    /// yet) while the person's own setup names a model — the CLI runs that
    /// one. The same before the catalog lands and after it (docs/90 11.2).
    /// Display only: nothing is sent from this.
    pub(crate) fn chip_model_id(&self) -> String {
        let id = self.model_id();
        self.picks.chip_model(id, &self.store, self.provider_kind(), &self.workspace)
    }

    /// The model picker's note when this session runs a model its catalog
    /// does not list, or `None`. Codex only: its `model/list` names just
    /// the models the installed CLI knows, while its config may name a
    /// newer one the CLI still runs. The menu then lists that
    /// model as a checked row of Baaz's own (`apply_model_catalog`), and
    /// the note says why it stands apart and what fixes it. The catalog's
    /// own ids are [`picks::Picks::catalog_efforts`]'s keys. Claude Code's catalog
    /// lists aliases a resolved full id never equals, and muse's flags the
    /// session's own row, so neither gets a note.
    pub(crate) fn unlisted_model_note(&self) -> Option<String> {
        // docs/90 9.7: a model the account was refused is left out
        // of the menu, and one row says so.
        if let Some(refused) = refused_models(self.provider_kind()).first() {
            let label = if self.provider_kind().has(provider::ProviderTrait::CatalogFlagsSessionModel) {
                Self::humanise_muse_model_id(refused)
            } else {
                refused.clone()
            };
            return Some(format!("{label} isn't available on this account, so the menu leaves it out."));
        }
        if !self.provider_kind().descriptor().model_menu.warns_about_unlisted || self.picks.catalog_efforts.is_empty() {
            return None;
        }
        let id = self.model_id();
        if id.is_empty() || self.picks.catalog_efforts.contains_key(&id) {
            return None;
        }
        let provider = self.provider_kind().label();
        Some(format!(
            "{id} isn't in this {provider}'s model list, which names only the models it knows: \
             {provider} may be older than the model. Update {provider} to list it with the others."
        ))
    }

    /// The chip shows connection progress while switching to an agent.
    /// Otherwise, providers whose catalog marks the
    /// session model use that label or a humanised model id. The others use
    /// the effective model's catalog label, the configured default label or
    /// the provider label when the model is unknown.
    pub fn model(&self) -> SharedString {
        if let Some(message) = self.connecting_agent() {
            return message.clone();
        }
        if self.provider_kind().has(provider::ProviderTrait::CatalogFlagsSessionModel) {
            return SharedString::from(self.muse_model_label());
        }
        let id = self.chip_model_id();
        let descriptor = self.provider_kind().descriptor();
        if id.is_empty() {
            return SharedString::from(descriptor.model_menu.default_label.unwrap_or(descriptor.label));
        }
        let label = self.model_label_for(&id);
        SharedString::from(label)
    }

    /// The models this view's catalog lists, as `(id, label, default)`,
    /// for an agent choosing one (`agents_available`). Codex's rows are
    /// only the ids its `model/list` named: the session's own off-list
    /// model, which the menu adds as a row, is left out.
    pub(crate) fn listed_models(&self) -> Vec<(String, String, bool)> {
        let only_catalog = self.provider_kind().descriptor().model_menu.warns_about_unlisted;
        self.picks.models
            .iter()
            .filter(|m| !only_catalog || self.picks.catalog_efforts.contains_key(&m.model_id))
            .map(|m| (m.model_id.clone(), m.display_label.clone(), m.is_default))
            .collect()
    }

    /// This view's cached muse `model/list` ids, for the muse start path:
    /// what [`crate::projects::muse_start_model`] checks a stored default
    /// against. A provider lane's catalog is another lane's list and reads
    /// as nothing here, and a muse view with no catalog yet contributes
    /// nothing — an empty cache never drops a default.
    pub(crate) fn cached_muse_catalog_ids(&self) -> Vec<String> {
        if !self.provider_kind().has(provider::ProviderTrait::CatalogFlagsSessionModel) {
            return Vec::new();
        }
        self.picks.models.iter().map(|m| m.model_id.clone()).collect()
    }

    /// Seed this view's cached muse `model/list` catalog in tests: one row
    /// per id, so the muse start path's catalog check has rows to read
    /// without a wire child behind the view.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn seed_test_catalog(&mut self, ids: &[&str]) {
        self.picks.models = ids
            .iter()
            .map(|id| ModelCatalogEntry {
                context_limit: None,
                description: None,
                display_label: (*id).to_owned(),
                is_active: false,
                is_default: false,
                model_id: (*id).to_owned(),
                provider_id: "muse".to_owned(),
                ..Default::default()
            })
            .collect();
    }

    /// What the Muse session's composer chip reads: the catalog's display
    /// label when a row names the session's model, else the model id
    /// humanised for display — never the bare provider id.
    fn muse_model_label(&self) -> String {
        let id = self.model_id();
        // Nothing names a model yet while Muse (or this draft's session on
        // it) is still starting: say so, never the bare lane name "Muse".
        if self.picks.shared_child_starting || (matches!(self.start, StartState::Starting(_)) && id == self.provider_id) {
            return format!("Starting {}\u{2026}", self.provider_kind().label());
        }
        if let Some(label) =
            self.picks.models.iter().find(|m| m.model_id == id).map(|m| m.display_label.clone())
        {
            return label;
        }
        Self::humanise_muse_model_id(&id)
    }

    /// A catalog row's label fit to show: muse 1.4.10's `model/list` sends
    /// the wire id as `displayLabel` (`muse-wonder-full-1.0`), so a label
    /// that is just the id reads humanised (`Muse Wonder Full 1.0`) — the
    /// chip, the menu rows and the active tag then all name a model the
    /// same way. A real display label passes through.
    pub(crate) fn muse_row_label(model_id: &str, label: &str) -> String {
        if label.is_empty() || label == model_id {
            Self::humanise_muse_model_id(model_id)
        } else {
            label.to_owned()
        }
    }

    /// Say whether the shared child (a provider with
    /// `ProviderTrait::SharedChild`) is still starting under this live,
    /// local draft.
    pub(crate) fn set_shared_child_starting(&mut self, starting: bool, cx: &mut Context<Self>) {
        if self.picks.shared_child_starting != starting {
            self.picks.shared_child_starting = starting;
            cx.emit(RuntimeEvent::MenusStale);
        }
    }

    /// A muse model id made fit for the chip: `muse-everyday` reads
    /// `Muse Everyday`. Words split on `-`/`_`, each capitalised; anything
    /// else passes through unchanged. The provider id itself humanises to
    /// its human label (`muse` → `Muse`), so a session with no model known
    /// yet still never wears the wire id.
    pub(crate) fn humanise_muse_model_id(id: &str) -> String {
        let words: Vec<String> = id
            .split(['-', '_'])
            .filter(|word| !word.is_empty())
            .map(|word| {
                let mut chars = word.chars();
                match chars.next() {
                    None => String::new(),
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                }
            })
            .collect();
        if words.is_empty() { id.to_owned() } else { words.join(" ") }
    }

    /// The context meter's state: the provider's own reading of the
    /// context the next request carries, joined with the session's
    /// cumulative counters for the breakdown. `None` — the meter absent —
    /// until a provider that reports context has reported it (the meter shows real context use or nothing; the old summed "N
    /// tokens" is gone).
    ///
    /// A provider whose context moves live ([`provider::ProviderTrait::
    /// LiveContextMeter`], Muse) always has a meter: before its first
    /// `session/contextUsage` it reads the cumulative totals, and a meter
    /// that appeared only after the first turn would move the toolbar
    /// under the person's hand. Claude Code and Codex report a reading at
    /// each turn's end (each request's on Codex).
    pub fn context(&self) -> Option<ContextMeterState> {
        let side = self.store.side();
        let reading = self.context_reading();
        if self.provider_kind().has(provider::ProviderTrait::LiveContextMeter) {
            let cumulative = side.totals.clone();
            let (used, window, pressure) = match reading {
                Some(usage) => (usage.used_tokens, usage.window_tokens, pressure(usage.pressure)),
                None => (cumulative.total_tokens, None, ContextPressure::Normal),
            };
            return Some(ContextMeterState {
                used_tokens: used,
                window_tokens: window,
                pressure,
                prompt_tokens: cumulative.prompt_tokens,
                output_tokens: cumulative.output_tokens,
                total_tokens: cumulative.total_tokens,
            });
        }
        let reading = reading?;
        let (prompt_tokens, output_tokens, _) = self.turn_totals();
        Some(ContextMeterState {
            used_tokens: reading.used_tokens,
            window_tokens: reading.window_tokens,
            pressure: pressure(reading.pressure),
            prompt_tokens,
            output_tokens,
            total_tokens: prompt_tokens + output_tokens,
        })
    }

    /// Every finished assistant turn's `TurnMeta` summed: prompt tokens,
    /// output tokens and cost (USD, zero where the provider reports none).
    /// Cache tokens are deliberately excluded: `TurnMeta` warns they may
    /// sit inside `tokens_in` depending on the provider's convention, so
    /// adding them double-counts.
    pub(crate) fn turn_totals(&self) -> (u64, u64, f64) {
        let mut prompt_tokens = 0u64;
        let mut output_tokens = 0u64;
        let mut cost = 0.0f64;
        if let Some(session) = self.session() {
            for turn in session.turns.iter() {
                if let Turn::Assistant { meta, .. } = turn {
                    prompt_tokens += meta.tokens_in;
                    output_tokens += meta.tokens_out;
                    cost += meta.cost_usd;
                }
            }
        }
        (prompt_tokens, output_tokens, cost)
    }

    /// this session's cached input as a share of its input,
    /// 0–100, from its turns (cache reads on Claude Code, cached tokens on
    /// Codex); `None` before any input.
    pub(crate) fn cache_pct(&self) -> Option<u32> {
        let (mut input, mut cached) = (0u64, 0u64);
        for turn in self.session()?.turns.iter() {
            if let Turn::Assistant { meta, .. } = turn {
                input += meta.tokens_in;
                cached += meta.cache_read_tokens.unwrap_or(0) + meta.cached_tokens;
            }
        }
        (input.max(cached) > 0).then(|| ((cached as f64 / input.max(cached) as f64) * 100.0).round() as u32)
    }

    pub(super) fn context_reading(&self) -> Option<&provider::facts::ContextReading> {
        #[cfg(feature = "probe")]
        if let Some(reading) = &self.probe.fake_context {
            return Some(reading);
        }
        self.store.side().context.as_ref()
    }

    /// Lock and relabel the draft together, or restore it if the open failed.
    pub(crate) fn set_switching_to(&mut self, provider: Option<ProviderId>, agent: Option<&str>, cx: &mut Context<Self>) {
        self.handoff.input_locked = provider.is_some();
        self.picks.switching_to = provider.map(|provider| picks::DraftSwitch {
            provider,
            connecting: (provider == ProviderId::Acp).then(|| {
                format!("Connecting to {}…", agent.unwrap_or_else(|| provider.label())).into()
            }),
        });
        cx.emit(RuntimeEvent::Changed);
    }

    pub(super) fn connecting_agent(&self) -> Option<&SharedString> {
        self.picks.switching_to.as_ref()?.connecting.as_ref()
    }

    pub(crate) fn configured_agent(&self) -> Option<baaz_core::acp_agents::Agent> {
        let id = crate::providers::configured_acp_agent_id(&self.session_id)?;
        crate::runtime::acp_agents()?.select(Some(id))
    }

    /// What the empty composer asks, and the empty session's hint under
    /// the hero: a configured agent by its own name (rule 14 allows it on
    /// the agent's own surfaces), else the session's provider's words. One
    /// source, so the hero and the composer never name two different
    /// things ("Ask ACP agent" over "Ask Antigravity…").
    pub(crate) fn ask_placeholder(&self) -> String {
        if let Some(message) = self.connecting_agent() {
            return message.to_string();
        }
        self.configured_agent()
            .map_or_else(|| self.provider_kind().composer_placeholder(), |agent| format!("Ask {}…", agent.name))
    }

    pub(crate) fn provider_choice_id(&self) -> String {
        if self.provider_kind() == ProviderId::ClaudeCode && !crate::settings_claude_accounts::accounts_now().is_empty() {
            return format!("{}{}", crate::providers::CLAUDE_ACCOUNT_CHOICE, self.claude_account().unwrap_or_default());
        }
        crate::providers::configured_acp_agent_id(&self.session_id)
            .map_or_else(|| self.provider_kind().as_str().to_owned(), |id| format!("acp:{id}"))
    }

    /// The added account this Claude Code session runs on (`None`: the
    /// default account, or not yet known), docs/93.
    pub(crate) fn claude_account(&self) -> Option<String> {
        baaz_core::claude_accounts::cached_session(&self.session_id).flatten()
    }

    /// The chip's name for a Claude Code session once accounts exist:
    /// "Claude Code · Work" (rule 14: the provider's own chip).
    pub(crate) fn claude_chip_name(&self) -> Option<String> {
        if self.provider_kind() != ProviderId::ClaudeCode {
            return None;
        }
        let word = crate::settings_claude_accounts::account_word(self.claude_account().as_deref())?;
        Some(format!("{} · {word}", ProviderId::ClaudeCode.label()))
    }

    pub(crate) fn agent_modes(&self) -> Option<provider::SessionModes> {
        self.lane_provider()?.session_modes()
    }

    pub(super) fn composer_mode_label(&self) -> String {
        if self.connecting_agent().is_some() {
            return "Mode".into();
        }
        self.agent_modes().and_then(|modes| {
            modes.available.into_iter().find(|mode| Some(&mode.id) == modes.current.as_ref()).map(|mode| mode.name)
        }).unwrap_or_else(|| self.mode_label().into())
    }

    pub(crate) fn mode_menu_selection(&self) -> usize {
        if let Some(modes) = self.agent_modes() {
            return modes.available.iter().position(|mode| Some(&mode.id) == modes.current.as_ref())
                .unwrap_or(modes.available.len());
        }
        self.modes().iter().position(|mode| *mode == self.mode()).unwrap_or(0)
    }

    /// The provider's own word for the
    /// mode in force, or the protocol's when the provider declares none.
    pub fn mode_label(&self) -> &'static str {
        let mode = self.mode();
        self.provider_kind().descriptor().mode(mode).map_or_else(|| mode.label(), |declared| declared.label)
    }

    /// The approval modes this session's provider runs, in its own picker
    /// order: the mode picker lists exactly these.
    pub(crate) fn modes(&self) -> Vec<PermissionMode> {
        self.provider_kind().descriptor().modes.iter().map(|declared| declared.id).collect()
    }

    /// The approval mode the server says the session is in — or, while the
    /// start is on the wire, the pick waiting to be applied when it lands,
    /// else the mode an opening provider view asked its child for.
    pub(crate) fn mode(&self) -> PermissionMode {
        if let StartState::Starting(StartQueue { mode: Some(mode), .. }) = &self.start {
            return *mode;
        }
        if let Some(mode) = self.opening_mode() {
            return mode;
        }
        self.session().map(|s| s.mode).unwrap_or_default()
    }

    /// Whether a turn is running, which is what the send button morphs on.
    /// Forget the running turn: its id, its ticker, and the last elapsed
    /// tick the footer painted.
    ///
    /// The three move together. A ticker that outlives its turn is exactly
    /// what paints a finished turn as still counting, and there is no way
    /// out of that from the window.
    /// Whether the person's Stop ended `turn_id`, taking the mark.
    pub(super) fn took_person_stop(&mut self, turn_id: &str) -> bool {
        self.turn.person_stopped.take().is_some_and(|stopped| stopped == turn_id)
    }

    pub(crate) fn clear_running(&mut self) {
        self.turn.running = None;
        self.turn.reply_done = None;
        self.asks.own_asks.turn_over();
        self.turn.ticker = None;
        self.turn.last_tick_secs = None;
    }

    /// The session's history from Baaz's own transcript store: what a reopen shows when the store holds a fresh copy, in place
    /// of the provider re-reading and re-folding its files. The turns are
    /// history — finished, modelled from their own footers — and the tail
    /// pins as after a paged-in history.
    pub(crate) fn load_stored_turns(&mut self, mut turns: Vec<aui_protocol::Turn>, cx: &mut Context<Self>) {
        // A branch's own first row stands above them: the provenance a
        // provider wrote into its transcript would be a second divider.
        if self.handoff.handoff_divider().is_some() {
            turns.retain(|turn| !matches!(turn.blocks(), [Block::Marker { kind: aui_protocol::MarkerKind::ForkedFrom, .. }]));
        }
        let mut session = self.store.session().cloned().unwrap_or_else(|| {
            aui_protocol::Session::new(
                self.session_id.clone(),
                baaz_core::handoff::wire_provider(self.provider_kind()),
                "",
                "",
            )
        });
        for turn in &turns {
            if let aui_protocol::Turn::Assistant { id, meta, .. } = turn {
                self.turn.completed_turns.insert(id.clone(), ());
                let report = self.provider_kind().descriptor().model_menu.session_model_report;
                if !meta.model.is_empty() && report.is_none_or(|report| report(&meta.model, None)) {
                    self.picks.history_model = Some(meta.model.clone());
                }
            }
        }
        settle_history(&mut turns);
        session.turns = turns;
        self.store.load(session);
        cx.emit(RuntimeEvent::EntriesAppended);
        cx.emit(SessionEvent::HistoryReady);
        cx.emit(RuntimeEvent::Changed);
    }

    #[cfg(feature = "probe")]
    /// Load a canned transcript into a read-only view (the
    /// `browser-chat-fixture` step: the agent card with no turn).
    pub(crate) fn load_fixture(&mut self, session: aui_protocol::Session, cx: &mut Context<Self>) {
        self.store.load(session);
        cx.emit(RuntimeEvent::EntriesAppended);
    }

    /// The transcript this view renders, when its session has loaded: what
    /// the agent card maps onto the library's card (R3).
    pub(crate) fn transcript_session(&self) -> Option<&aui_protocol::Session> {
        self.store.session()
    }

    /// Whether the provider lane already saw this turn finish: a late
    /// admission or a re-delivered start for it is stale, never new work.
    /// The application reads this off the [`SessionEvent::ProviderTurnAccepted`]
    /// turn id before arming the row (W8c).
    pub fn provider_turn_finished(&self, turn_id: &str) -> bool {
        self.turn.completed_turns.contains(self.streamed_turn_id(turn_id))
    }

    /// The id the turn an ack named streams under: the adapter's
    /// `TurnIdentified` alias when one arrived, else the ack's own id
    /// (Codex and Muse ack the streamed id itself).
    pub(crate) fn streamed_turn_id<'a>(&'a self, accepted: &'a str) -> &'a str {
        self.turn.turn_aliases.get(accepted).map_or(accepted, String::as_str)
    }

    /// Whether `turn` ended on questions it leaves to the person: the
    /// newest turn, complete, with none of its questions answered. A stopped
    /// or failed one asks nothing more.
    pub(crate) fn ended_on_questions(&self, turn: &aui_protocol::Turn) -> bool {
        self.turn.running.is_none()
            && self.store.session().and_then(|session| session.turns.last()).is_some_and(|last| last.id() == turn.id())
            && turn.blocks().iter().any(|block| matches!(block, Block::Question { answer: None, .. }))
            && !turn.blocks().iter().any(|block| {
                matches!(block, Block::Error { .. } | Block::Marker { kind: aui_protocol::MarkerKind::TurnCancelled, .. })
            })
    }

    pub fn row_pending(&self) -> (Option<String>, Option<String>) {
        use aui_protocol::ApprovalState;
        let mut approval: Option<String> = None;
        let mut question: Option<String> = None;
        if let Some(session) = self.store.session() {
            for turn in session.turns.iter() {
                // A turn that is over settles its cards for row purposes:
                // the fold moves a card off Pending only on a server echo,
                // and a cancelled turn (Codex "Deny and stop") can end with
                // no echo — its card would read Pending forever, pinning
                // the row on "Needs approval" (B3b).
                let over = self.turn.turn_over(turn.id());
                if over && !self.ended_on_questions(turn) {
                    continue;
                }
                for block in turn.blocks() {
                    match block {
                        // Its questions are still the person's; an approval
                        // is not.
                        Block::Approval { .. } if over => {}
                        Block::Approval { command, state: ApprovalState::Pending, .. } => {
                            approval = Some(command.clone());
                        }
                        Block::Question { prompt, answer: None, .. } => {
                            question = Some(prompt.clone());
                        }
                        _ => {}
                    }
                }
            }
        }
        if approval.is_none() {
            approval = self.asks.external_approvals.pending().last().map(|tap| tap.headline.clone());
        }
        if question.is_none() {
            question = self.asks.external_questions.newest_headline();
        }
        (approval, question)
    }

    /// Whether the running turn's reply has fully arrived while the turn is
    /// still open: after the `agentMessage` completes and `session/tokenUsage`
    /// arrives, Muse runs `reminderChild` items (memory reminders) for 30–70 s
    /// before `turn/completed`.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub fn reply_complete_for_running_turn(&self) -> bool {
        self.reply_complete_in_fold()
    }

    /// Read reply completion directly from the fold after a lane event,
    /// before the render cache has seen the change.
    fn reply_complete_in_fold(&self) -> bool {
        let Some(running) = self.turn.running.as_ref() else { return false };
        self.store
            .session()
            .and_then(|session| session.turns.iter().rev().find(|turn| turn.id() == running.turn_id))
            .is_some_and(reply_complete)
    }

    /// A lane event moved the fold or the facts: re-read whether the
    /// running turn's reply is done. `usage_landed` is a fresh token-usage
    /// reading — a model call just ended — which, over a whole reply, says
    /// the call ended on the reply rather than on a tool call still being
    /// composed. Only a provider with a reminder tail tracks it. Emits
    /// [`SessionEvent::ReplyComplete`] on the edge, so the row re-reads.
    pub(crate) fn note_reply_progress(&mut self, usage_landed: bool, cx: &mut Context<Self>) {
        if !self.provider_kind().has(provider::ProviderTrait::ReminderTail) {
            return;
        }
        let complete = self.reply_complete_in_fold();
        if !complete {
            self.turn.reply_done = None;
            return;
        }
        // A call that ended asking for tools goes on: the words were
        // said before them, and the calls show only once they are let through.
        if usage_landed && !self.store.side().calls_tools && self.turn.reply_done.is_none() {
            self.turn.reply_done = self.turn.running.as_ref().map(|running| running.turn_id.clone());
            cx.emit(SessionEvent::ReplyComplete { session_id: self.session_id.clone() });
            cx.emit(RuntimeEvent::Changed);
        }
    }

    /// Whether the running turn is on Muse's `reminderChild` tail: its reply
    /// is whole, the model call that wrote it has ended, and the turn stays
    /// open. Only Muse reports that tail — a Codex or Claude Code turn open
    /// past its reply is still working on something the provider never
    /// named (seen on a Codex turn, 2026-10-17).
    pub fn on_reminder_tail(&self) -> bool {
        self.provider_kind().has(provider::ProviderTrait::ReminderTail)
            && self.turn.running.as_ref().is_some_and(|running| self.turn.reply_done.as_deref() == Some(running.turn_id.as_str()))
            && self.reply_complete_in_fold()
    }

    /// The reminder tail reads as a finished turn: the
    /// reply is done and nothing waits on the person. The composer is
    /// ready, the row stops reading `Working`, the transcript draws the
    /// turn settled, and a quiet note says the provider is saving
    /// memories. The turn itself stays open until its `turn/completed`.
    pub fn saving_memories(&self) -> bool {
        self.on_reminder_tail()
            && !self.waiting_on_you().is_some_and(|(approvals, questions)| approvals + questions > 0)
    }

    /// Whether the session reads as working: busy, and not on a tail that
    /// reads as finished. What the stop button, the inline progress row,
    /// the live transcript tail and the sidebar row stand on; the stop
    /// itself (Escape) and the guards that must not race the provider
    /// still read [`TurnFlow::busy`](super::runtime_parts::TurnFlow::busy).
    pub fn working(&self) -> bool {
        self.turn.busy() && !self.saving_memories()
    }
}

impl super::runtime_parts::TurnFlow {
    pub(super) fn stored_display(&self, turn: &str, text: &str) -> Option<&String> {
        self.display_overrides.by_turn.get(turn).or_else(|| self.display_overrides.branch_inputs.get(text))
    }

    /// Remember the bubble text for a provider submit carrying
    /// `display_text`: it waits for the provider's echo of the submit, which
    /// names the user turn it is then kept under ([`SessionRuntime::display_override_for`]).
    /// The adapter folds already substitute live; the kept text is what a
    /// replayed history folds against after a restart.
    pub(crate) fn remember_display_text(&mut self, full_text: String, display: String) {
        if display.trim().is_empty() || display == full_text || full_text.len() > 131_072 {
            return;
        }
        if self.pending_displays.len() < 64 {
            self.pending_displays.push((full_text, display));
        }
    }

    /// Whether a turn is in flight on this view: submitted and no
    /// `turn/started` yet, or the server says it runs. A sending view is no
    /// draft, even before its row exists.
    pub fn busy(&self) -> bool {
        self.running.is_some() || self.submitting
    }

    /// What the sidebar row stands on while this session waits on a person:
    /// the newest pending approval's exact command and the newest
    /// unanswered question's prompt, in fold order (forward walk, last hit
    /// wins — the same block the transcript's own phase scan reads first).
    /// Live off the fold, so a caller that just applied an event reads the
    /// event's world, never a stale snapshot. Provider-lane taps live
    /// beside the fold, not inside it, so the lane's newest pending
    /// headline stands in when the fold holds nothing — without this a
    /// Codex approval mid-turn read `Working` on the row.
    /// Whether `turn_id` names a turn that already ended: finished on the
    /// lane, or re-delivered after finishing. What [`SessionRuntime::row_pending`]
    /// reads so a turn that is over settles its cards for row purposes.
    pub(super) fn turn_over(&self, turn_id: &str) -> bool {
        self.completed_turns.contains(turn_id)
    }
}
