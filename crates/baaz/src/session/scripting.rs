//! `--steps` for a session: the verbs that drive one session from
//! the command line, for screenshots and smoke runs.
//!
//! Part of [`SessionRuntime`] (the model half: what it does to the
//! session) and [`SessionView`] (the drawing half: fields, menus, focus);
//! see [`crate::session`] for what each entity owns and why these are
//! their own files.

use super::*;
use crate::steps::StepResult;

thread_local! {
    /// Where each session view's composer last painted (window
    /// coordinates), for `meter-hover`.
    static COMPOSER_BOUNDS: std::cell::RefCell<std::collections::HashMap<gpui::EntityId, gpui::Bounds<gpui::Pixels>>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Record where `view`'s composer painted.
pub(super) fn note_composer_bounds(view: gpui::EntityId, bounds: gpui::Bounds<gpui::Pixels>) {
    COMPOSER_BOUNDS.with(|map| map.borrow_mut().insert(view, bounds));
}

impl SessionRuntime {
    // -------------------------------------------------------------- scripting

    // One handler per `--steps` verb that needs more than a single existing
    // call. The verb table that reaches them — and the parser, the runner and
    // the cost notes — is [`crate::steps`]; these are only the bodies that
    // touch this view's own state, which is why they live here.
    //
    // Every handler returns a [`StepResult`]: `Err(reason)` whenever the
    // step could not do what it says (a payload naming nothing, no card to
    // answer, a send the view held back), so the runner stops the script
    // there instead of capturing a window where nothing happened.

    /// Why a provider command sent now would go nowhere: the lane is still
    /// opening (or never opened), and [`Self::provider_send`] would only
    /// banner. `None` when a provider is attached.
    fn step_lane_refusal(&self) -> Option<String> {
        if self.lane_provider().is_some() {
            return None;
        }
        Some(if self.is_starting() {
            "the session is still starting: no provider lane to send on".to_owned()
        } else {
            "the session did not start: no provider lane to send on".to_owned()
        })
    }

    /// `send:<text>`: send `text` as a turn, as the composer's Enter does
    /// without touching the composer. Fails on empty text, and when the
    /// view holds the send back instead of handing it to the provider — a
    /// failed start, a retired or quiescing handoff source, another
    /// window's lease, the billing guard, images the provider cannot take
    /// — or there is no provider lane to carry it. The reason is the
    /// banner the view raised. **Costs a turn** when it succeeds.
    pub(crate) fn step_send(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        if rest.trim().is_empty() {
            return Err("no text to send".into());
        }
        let lane = self.step_lane_refusal();
        let before = self.turn.pending_optimistic.len();
        self.send_text(rest.to_owned(), cx);
        // Only a send handed to the provider folds its optimistic bubble;
        // every hold in `submit` returns before that, restoring the words.
        if self.turn.pending_optimistic.len() <= before {
            return Err(self.notices.banner_text().map(str::to_owned).unwrap_or_else(|| "the send was held back".into()));
        }
        match lane {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }

    /// `agents-md-suggest` (probe): the one-line suggestion to add a
    /// well-used memory note to AGENTS.md, for a note
    /// "GB postcode rule"; nothing is written unless it is pressed.
    pub(crate) fn step_agents_md_suggest(&mut self, cx: &mut Context<Self>) -> StepResult {
        let repo = std::path::PathBuf::from(self.workspace_path());
        self.suggest_agents_md("GB postcode rule", repo.join("gb-postcode-rule.md"), repo, cx);
        Ok(())
    }

    /// `memory-rows` (probe): a settled turn whose agent found two past
    /// sessions, saved a note and removed one, loaded into
    /// this session as its history — the rows those three outcomes draw.
    pub(crate) fn step_memory_rows(&mut self, cx: &mut Context<Self>) -> StepResult {
        use aui_protocol::{Block, ToolBody, ToolKind, ToolStatus, Turn, TurnMeta};
        let call = |id: &str, tool: &str, result: serde_json::Value| Block::ToolCall {
            id: id.into(),
            kind: ToolKind::Mcp { server: "baaz".into(), tool: tool.into() },
            verb: format!("baaz \u{b7} {tool}"),
            target: String::new(),
            status: ToolStatus::Success,
            duration_ms: Some(40),
            body: ToolBody::Mcp { params: Vec::new(), result_json: result.to_string() },
            diff_stat: None,
        };
        let found = serde_json::json!({"scope": "project", "results": [
            {"session": "s-old", "title": "GB postcode validation", "provider": "claude-code", "project": "shop", "date": "2026-11-20", "snippet": "…", "preview": "/tmp/session-previews/s-old.md"},
            {"session": "s-older", "title": "Checkout address form", "provider": "codex", "project": "shop", "date": "2026-11-12", "snippet": "…", "preview": "/tmp/session-previews/s-older.md"},
        ]});
        let turns = vec![
            Turn::User { id: "u-mem".into(), text: "How did we decide to validate GB postcodes? Remember it for next time, and forget the old note about stripping spaces.".into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None },
            Turn::Assistant {
                id: "a-mem".into(),
                blocks: vec![
                    call("c1", "session_search", found),
                    call("c2", "memory_save", serde_json::json!({"saved": "GB postcode rule", "scope": "project memory", "path": "/tmp/claude-memory/shop/gb-postcode-rule.md"})),
                    call("c3", "memory_edit", serde_json::json!({"removed": "Strip postcode spaces", "scope": "project memory", "path": "/tmp/claude-memory/shop/strip-postcode-spaces.md"})),
                    // docs/90 6.5: Claude's own Write into the shared folder.
                    Block::ToolCall {
                        id: "c4".into(),
                        kind: ToolKind::Write,
                        verb: "Write".into(),
                        target: "/tmp/claude-memory/shop/postcode-spacing.md".into(),
                        status: ToolStatus::Success,
                        duration_ms: Some(12),
                        body: ToolBody::None,
                        diff_stat: None,
                    },
                    Block::Text { text: "GB postcodes are checked with the official regex and spaces are never stripped — the payments API rejects them. I saved that as a project note and removed the old one.".into(), streaming: false },
                ],
                meta: TurnMeta::default(),
                timestamp: None,
            },
        ];
        self.load_stored_turns(turns, cx);
        Ok(())
    }

    /// `steer-mid-turn`: a running turn the person steers, folded live as the
    /// provider sends it — work, the echoed steer, more work and a permission
    /// card (docs/90 1.4: the card stays in sight, below the steer). No turn
    /// is sent. `Err` when the turn did not split at the steer.
    pub(crate) fn step_steer_mid_turn(&mut self, cx: &mut Context<Self>) -> StepResult {
        use aui_protocol::{Block, Delta, Turn, TurnMeta};
        if self.turn.turn_running() {
            return Err("steer-mid-turn: a turn runs already".into());
        }
        let (session, turn, steer) = (self.session_id.clone(), "steer-fixture-turn", "steer-fixture-echo");
        let text = |words: &str| Delta::BlockAdded { turn_id: turn.into(), block: Block::Text { text: words.into(), streaming: false } };
        let user = |id: &str, words: &str| Delta::TurnStarted { turn: Turn::User { id: id.into(), text: words.into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None } };
        let batches = vec![
            vec![user("steer-fixture-ask", "Add a validator for the habit packs"), Delta::TurnStarted { turn: Turn::Assistant { id: turn.into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } }],
            vec![text("I'll read the plan, then run the tests that are there."), text("All 37 tests pass. The validator now uses the shared normaliser.")],
            vec![user(steer, "Also refuse a pack with no habits")],
            vec![
                text("I'll add that rule and look at how earlier packs were checked."),
                Delta::BlockAdded {
                    turn_id: turn.into(),
                    block: Block::Approval {
                        id: "steer-fixture-card".into(),
                        tool: "shell".into(),
                        command: "npm test -- packs".into(),
                        reason: "Run the pack tests".into(),
                        cwd: String::new(),
                        capabilities: Vec::new(),
                        scope: aui_protocol::ApprovalScope::ThisCommand,
                        body_kind: aui_protocol::ApprovalBodyKind::Command,
                        state: aui_protocol::ApprovalState::Pending,
                        rule: None,
                        choices: Vec::new(),
                        stages: Vec::new(),
                        current_stage: None,
                        badges: aui_protocol::ApprovalBadges::default(),
                        feedback: None,
                        resolved_by: None,
                        changes: Vec::new(),
                    },
                },
            ],
        ];
        // A provider that says so itself when a turn runs (the replay's).
        self.fold_provider_events(vec![provider::ProviderEvent::TurnRunning { session_id: session.clone(), turn_id: turn.into() }], cx);
        for deltas in batches {
            self.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(session.clone()), deltas }], cx);
        }
        let part = Self::steer_part_id(turn, 1);
        let last: Vec<String> = self.session().map(|s| s.turns.iter().rev().take(3).rev().map(|t| t.id().to_owned()).collect()).unwrap_or_default();
        if last != [turn, steer, part.as_str()] || self.turn.live_turn_id().as_deref() != Some(part.as_str()) {
            return Err(format!("steer-mid-turn: the turn did not go on below the steer: {last:?}"));
        }
        Ok(())
    }

    /// `bury-card`: after `steer-mid-turn`, its card waits for real, and what
    /// buried it (plan 101 F12): the reply goes on below it, three messages
    /// wait in the queue and a failure's banner stands. `Err` with no turn
    /// running.
    pub(crate) fn step_bury_card(&mut self, cx: &mut Context<Self>) -> StepResult {
        use aui_protocol::{Block, Delta};
        let turn = self.turn.live_turn_id().ok_or("bury-card: no turn runs")?;
        // The fixture's card is drawn only: its request, parked, makes it wait.
        let request = crate::providers::ExternalApproval {
            id: "steer-fixture-card".into(),
            session_id: self.session_id.clone(),
            provider: self.provider_kind(),
            options: Vec::new(),
            headline: "npm test -- packs".into(),
            reason: "Run the pack tests".into(),
            stage_token: None,
            decision_sent: None,
        };
        self.inject_external_approval(request, cx);
        let words = "The pack tests need the network, so I'm reading the fixtures while you decide. ".repeat(6);
        let deltas = (0..8).map(|_| Delta::BlockAdded { turn_id: turn.clone(), block: Block::Text { text: words.clone(), streaming: false } }).collect();
        self.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(self.session_id.clone()), deltas }], cx);
        for (n, text) in ["Then update the release note", "Check the sitemap too", "And tell me what is left"].into_iter().enumerate() {
            self.turn.held.push(super::HeldSend { id: format!("{}fixture-{n}", super::HELD_ROW_PREFIX), text: text.to_owned(), stopped: false });
        }
        self.notices.acting = Some("compact this conversation");
        self.report_provider_error(&provider::ProviderError::told("a turn is running; compact when it finishes"), cx);
        self.notices.acting = None;
        cx.emit(RuntimeEvent::Changed);
        Ok(())
    }

    /// `send-held:<text>`: a send the billing rule must hold. `Err` when it left, or was held for anything else.
    pub(crate) fn step_send_held(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        if rest.trim().is_empty() {
            return Err("no text to send".into());
        }
        self.send_text(rest.to_owned(), cx);
        if self.notices.billing_hold.is_some() {
            Ok(())
        } else {
            Err(format!("send-held: not held by billing ({})", self.notices.banner_text().map(str::to_owned).unwrap_or_else(|| "it left".into())))
        }
    }
}

impl SessionView {
    /// `send-anyway`: the billing hold's "Send anyway" — sends what the
    /// guard held back (the restored prompt, or the composer's draft and
    /// attachments). Fails, changing nothing, when nothing is held to send.
    pub(crate) fn step_send_anyway(&mut self, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        let held = self.runtime.read(cx).recall.pending_prompt.is_some()
            || !self.draft_is_empty(cx)
            || !self.runtime.read(cx).attachments.images.is_empty()
            || !self.runtime.read(cx).attachments.files.is_empty();
        if !held {
            return Err("nothing held back to send".into());
        }
        self.send_anyway(window, cx);
        Ok(())
    }
}

impl SessionRuntime {
    /// `steer:<text>`: interject `text` into the running turn. Fails on
    /// empty text, when the provider does not offer steering, when no turn
    /// is running, or with no provider lane — each of which banners and
    /// keeps the words rather than steering.
    pub(crate) fn step_steer(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        if rest.trim().is_empty() {
            return Err("no text to steer with".into());
        }
        let refusal = if !crate::providers::capability_state(self.provider_kind(), provider::Capability::SteerTurn)
            .allows_attempt()
        {
            Some(self.steer_gate().unwrap_or_else(|| "steering is not available on this provider".into()))
        } else if self.turn.running.is_none() {
            Some("no running turn to steer".to_owned())
        } else {
            self.step_lane_refusal()
        };
        self.steer_text(rest.to_owned(), cx);
        refusal.map_or(Ok(()), Err)
    }
}

impl SessionView {
    /// `confirm`: Enter on the open composer menu. Fails when no menu is
    /// open (Enter on nothing).
    pub(crate) fn step_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        if self.overlays.read(cx).menu().is_none() {
            return Err("no menu is open".into());
        }
        self.confirm_menu(window, cx);
        Ok(())
    }
}

impl SessionRuntime {
    /// `setmodel:<id>`: pick a model without opening the picker. Fails,
    /// changing nothing, on an empty id, when the provider does not offer
    /// model switching, or when the session's catalog is known and does not
    /// list the id. With no catalog yet (offline, still listing) the pick
    /// goes through as the picker's would, recorded on the chip.
    pub(crate) fn step_setmodel(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        let model = rest.trim();
        if model.is_empty() {
            return Err("no model id".into());
        }
        if !crate::providers::capability_state(self.provider_kind(), provider::Capability::SessionConfig)
            .allows_attempt()
        {
            return Err(crate::providers::gate(self.provider_kind(), provider::Capability::SessionConfig)
                .unwrap_or_else(|| "model switching is not available on this provider".into()));
        }
        if !self.picks.models.is_empty() && !self.picks.models.iter().any(|row| row.model_id == model) {
            let known: Vec<&str> = self.picks.models.iter().map(|row| row.model_id.as_str()).collect();
            return Err(format!("the session does not offer model `{model}`; it offers {}", known.join(", ")));
        }
        self.set_model(model, cx);
        Ok(())
    }

    /// `compact`: compact the session's context now. Fails when the
    /// provider does not offer compaction or there is no provider lane —
    /// both banner the reason. A provider's own `noop` answer arrives later
    /// as a toast and is not this step's failure.
    pub(crate) fn step_compact(&mut self, cx: &mut Context<Self>) -> StepResult {
        let refusal = if !crate::providers::capability_state(self.provider_kind(), provider::Capability::CompactSession)
            .allows_attempt()
        {
            Some(
                crate::providers::gate(self.provider_kind(), provider::Capability::CompactSession)
                    .unwrap_or_else(|| "compacting is not available on this provider".into()),
            )
        } else {
            self.step_lane_refusal()
        };
        self.compact(cx);
        refusal.map_or(Ok(()), Err)
    }

    /// `image:<path>` / `file:<path>`: attach the file at `path` as the `+`
    /// menu does. Fails, attaching nothing, on an empty or missing path;
    /// fails after the attempt when nothing was attached — an image on a
    /// provider without image input, the per-turn file cap, or a file that
    /// could not be read (left as a failed chip).
    pub(crate) fn step_attach(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        let path = rest.trim();
        if path.is_empty() {
            return Err("no path".into());
        }
        if !std::path::Path::new(path).exists() {
            return Err(format!("no file at `{path}`"));
        }
        let (images, files, failed) = (self.attachments.images.len(), self.attachments.files.len(), self.attachments.failed_chips.len());
        self.attach_paths(vec![path.into()], cx);
        if self.attachments.images.len() > images || self.attachments.files.len() > files {
            return Ok(());
        }
        if self.attachments.failed_chips.len() > failed {
            let reason = self.attachments.failed_chips.last().map(|(_, _, reason)| reason.to_string()).unwrap_or_default();
            return Err(format!("`{path}` could not be attached: {reason}"));
        }
        Err(self.notices.banner_text().map(str::to_owned).unwrap_or_else(|| format!("`{path}` was not attached")))
    }

    /// `shell:<command>`: run `command` out of turn (`session/userShell`).
    /// Fails on an empty command, and when the run is refused — the
    /// provider does not offer it, another window holds the session, or
    /// there is no provider lane — each of which banners.
    pub(crate) fn step_shell(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        let command = rest.trim();
        if command.is_empty() {
            return Err("no command".into());
        }
        let refusal = if !crate::providers::capability_state(self.provider_kind(), provider::Capability::SessionShell)
            .allows_attempt()
        {
            Some(
                crate::providers::gate(self.provider_kind(), provider::Capability::SessionShell)
                    .unwrap_or_else(|| "shell commands are not available on this provider".into()),
            )
        } else if let Some(notice) = self.notices.lease_notice.clone() {
            Some(notice)
        } else {
            self.step_lane_refusal()
        };
        self.run_user_shell(command.to_owned(), cx);
        refusal.map_or(Ok(()), Err)
    }

    /// `fork`: fork at the newest completed turn. Fails, sending nothing,
    /// when the provider does not offer forking (after bannering why, as
    /// the command does), when there is no completed turn to fork at, or
    /// with no provider lane. A refusal the provider answers later banners
    /// and is not seen here.
    pub(crate) fn step_fork(&mut self, cx: &mut Context<Self>) -> StepResult {
        if !crate::providers::capability_state(self.provider_kind(), provider::Capability::ForkSession)
            .allows_attempt()
        {
            self.fork(None, cx);
            return Err(crate::providers::gate(self.provider_kind(), provider::Capability::ForkSession)
                .unwrap_or_else(|| "forking is not available on this provider".into()));
        }
        if self.newest_completed_turn().is_none() {
            return Err("no completed turn to fork from".into());
        }
        let lane = self.step_lane_refusal();
        self.fork(None, cx);
        lane.map_or(Ok(()), Err)
    }

    /// `reply-has:<words>`: `Err` unless the newest
    /// answer in this session quotes `<words>` — after a branch, ask it to
    /// repeat the fork-point turn and this fails on a fork whose history is
    /// drawn but was never loaded.
    pub(crate) fn step_reply_has(&self, rest: &str) -> StepResult {
        let want = rest.trim();
        if want.is_empty() {
            return Err("reply-has: no words to look for".into());
        }
        let newest = self.session().and_then(|session| {
            session.turns.iter().rev().find_map(|turn| match turn {
                aui_protocol::Turn::Assistant { id, blocks, .. } if !id.starts_with("marker:") => {
                    let text: String = blocks
                        .iter()
                        .filter_map(|block| match block {
                            aui_protocol::Block::Text { text, .. } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    (!text.trim().is_empty()).then_some(text)
                }
                _ => None,
            })
        });
        match newest {
            Some(text) if text.contains(want) => Ok(()),
            Some(_) => Err(format!("reply-has: the newest answer does not quote `{want}`")),
            None => Err("reply-has: no answer yet".into()),
        }
    }
}

impl SessionView {
    /// `name:<title>`: `/name <title>`, renaming the session. Fails on an
    /// empty name — which the command would read as "open the field" or
    /// "clear the name", neither of which is naming.
    pub(crate) fn step_name(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        if rest.trim().is_empty() {
            return Err("no name".into());
        }
        self.run_command_with(crate::overlays::Command::Name, rest.to_owned(), window, cx);
        Ok(())
    }
}

impl SessionRuntime {
    /// `fixture-models`: a fixed three-row catalog shaped like Muse's own
    /// (owner screenshot 2026-10-30), each row listing reasoning levels (the
    /// effort chip walks them) — offline, no catalog request, nothing
    /// persisted.
    pub(crate) fn step_fixture_models(&mut self, cx: &mut Context<Self>) -> StepResult {
        let levels: Vec<String> = ["minimal", "low", "medium", "high", "xhigh"].map(str::to_owned).to_vec();
        let row = |id: &str, label: &str, default: bool, active: bool| ModelCatalogEntry {
            model_id: id.to_owned(),
            display_label: label.to_owned(),
            description: Some("A sample catalog row for captures.".to_owned()),
            is_active: active,
            is_default: default,
            provider_id: "meta".to_owned(),
            context_limit: Some(1_000_000),
            efforts: levels.clone(),
            default_reasoning_effort: Some("medium".to_owned()),
            effort_notes: Vec::new(),
        };
        self.picks.models = vec![
            row("muse-wonder-1.0", "Muse Wonder 1.0", true, false),
            row("muse-spark-1.3", "Muse Spark 1.3", false, false),
            row("muse-spark-1.2", "Muse Spark 1.2", false, true),
        ];
        self.picks.models_error = None;
        self.probe.models_fixture = true;
        cx.emit(RuntimeEvent::MenusStale);
        Ok(())
    }

    /// `fixture-models-unlisted`: a Codex catalog that does not list the
    /// model the session runs — an older CLI under a config naming a newer
    /// model (owner round B3) — folded through the real catalog path, so
    /// the model picker lists that model as its own checked row with the
    /// note under the rows. Fails on a session that is not Codex's, where
    /// no note is drawn.
    pub(crate) fn step_fixture_models_unlisted(&mut self, cx: &mut Context<Self>) -> StepResult {
        // This capture fixture supplies the Codex wire's particular model rows.
        let expected = crate::providers::ProviderId::Codex;
        if self.provider_kind() != expected {
            return Err(format!("the session is not a {} session", expected.label()));
        }
        let row = |id: &str, label: &str, default: bool| provider::ModelSummary {
            id: id.to_owned(),
            label: label.to_owned(),
            active: false,
            efforts: ["low", "medium", "high", "xhigh"].map(str::to_owned).to_vec(),
            hidden: false,
            is_default: default,
            description: Some("A sample catalog row for captures.".to_owned()),
            default_effort: Some("medium".to_owned()),
            effort_notes: Vec::new(),
            unavailable_modes: Vec::new(),
        };
        self.picks.history_model = Some("gpt-6.2-sol".to_owned());
        self.probe.models_fixture = true;
        self.apply_model_catalog(vec![row("gpt-6.1-sol", "GPT-6.1-Sol", true), row("gpt-6.1-astra", "GPT-6.1-Astra", false)], "openai", cx);
        if self.unlisted_model_note().is_none() {
            return Err("the fixture catalog folded without a note".into());
        }
        Ok(())
    }
}

impl SessionView {
    /// `meter-hover`: rest the pointer on the context meter — one mouse
    /// move dispatched at the ring, as a person's pointer would — so the
    /// breakdown opens by hover, with nothing pinned (A-027). The ring sits
    /// at the right end of the quiet row under the box, 17 px in from the
    /// composer's right edge (the row's 2 px pad, the pill's 8, half the 14
    /// px ring) and half a control's height up from its bottom. Fails before
    /// the composer has painted, and where the session has no meter.
    pub(crate) fn step_meter_hover(&mut self, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        if self.runtime.read(cx).context().is_none() {
            return Err("this session has no context meter".into());
        }
        let bounds = COMPOSER_BOUNDS.with(|map| map.borrow().get(&cx.entity_id()).copied()).ok_or("the composer has not painted yet")?;
        let control = { let app: &gpui::App = cx; aui_tokens::ActiveAui::aui(app).metrics.control_md };
        let at = gpui::point(bounds.right() - px(17.0), bounds.bottom() - control / 2.0);
        window.defer(cx, move |window, cx| {
            window.dispatch_event(gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent { position: at, ..Default::default() }), cx);
        });
        Ok(())
    }

    /// `meter`: pin the context meter's breakdown open, as the keyboard's
    /// opener does (idempotent: an open breakdown stays open). No meter
    /// fails the step.
    pub(crate) fn step_meter(&mut self, cx: &mut Context<Self>) -> StepResult {
        if self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::Meter) || self.toggle_meter(cx) {
            Ok(())
        } else {
            Err("this session has no context meter".into())
        }
    }
}

impl SessionRuntime {
    /// `context:<used>/<window>/<level>`: a pressure state the echo provider
    /// cannot be pushed into — a synthetic `session/contextUsage`, only ever
    /// reachable from this flag. An empty payload clears it; one that does
    /// not parse fails and changes nothing.
    pub(crate) fn step_context(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        if rest.trim().is_empty() {
            self.probe.fake_context = None;
        } else {
            let reading = parse_context(rest.trim()).ok_or_else(|| format!("`{rest}` is not <used>/<window>/<level>"))?;
            self.probe.fake_context = Some(reading);
        }
        cx.emit(RuntimeEvent::Changed);
        Ok(())
    }
}

impl SessionView {
    /// `plus`: toggle the composer's `+` menu.
    pub(crate) fn step_plus(&mut self, cx: &mut Context<Self>) -> StepResult {
        // The click's own path, so a scripted open closes any open menu too.
        self.toggle_plus_menu(cx);
        Ok(())
    }

    /// `drop`: raise the drop overlay.
    pub(crate) fn step_drop(&mut self, cx: &mut Context<Self>) -> StepResult {
        self.set_dragging(true, cx);
        Ok(())
    }

    /// `command:<filter>` / `mention:<filter>`: type the sigil and the filter
    /// into the draft, which is what opens the caret popover.
    pub(crate) fn step_caret_menu(&mut self, sigil: &str, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        let text = format!("{sigil}{rest}");
        self.set_draft(text, window, cx);
        self.on_draft_changed(cx);
        Ok(())
    }
}

impl SessionRuntime {
    /// `setmode:<mode>`: `session/setApprovalMode`, without opening the
    /// picker. An unknown mode fails and changes nothing.
    pub(crate) fn step_setmode(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        let mode = self
            .modes()
            .into_iter()
            .find(|m| format!("{m:?}").eq_ignore_ascii_case(rest) || m.label().eq_ignore_ascii_case(rest))
            .ok_or_else(|| format!("unknown approval mode `{rest}`"))?;
        self.set_mode(mode, cx);
        Ok(())
    }
}

impl SessionView {
    /// `setprovider:<id>`: the provider picker's menu row as a verb —
    /// the same [`SessionView::pick_provider`] the click and Enter
    /// paths call, so the no-live-switch invariant holds here too: a
    /// fresh session swaps lanes through the application, and a
    /// session with turns starts a new session on the pick instead.
    /// That second case still starts the new session but fails the step,
    /// saying so, rather than reading as an in-place swap. A provider
    /// disabled in Settings is refused (with the menu's toast) and fails.
    /// An unknown id fails and changes nothing — never the registry
    /// fallback (which would open Muse for a typo).
    /// A setter, not a toggle: repeating the pick is a no-op success.
    ///
    /// `setprovider:acp:<id or name>` picks a configured agent, as its row
    /// in the menu does: an unsent draft reopens on the agent, a session
    /// with turns raises the hand-off confirm (and fails the step, saying
    /// so). An agent that is not configured fails and changes nothing.
    pub(crate) fn step_setprovider(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        let id = rest.trim();
        if let Some(wanted) = id.strip_prefix("acp:") {
            return self.step_setprovider_agent(wanted.trim(), cx);
        }
        let picked = ProviderId::all()
            .iter()
            .find(|p| p.as_str() == id)
            .copied()
            .ok_or_else(|| format!("unknown provider `{rest}`; known providers are muse, claude-code, codex, acp:<agent>"))?;
        if picked == self.runtime.read(cx).provider_kind() {
            self.pick_provider(picked.as_str(), cx);
            return Ok(());
        }
        if !crate::settings_providers::live_visible_provider_ids().contains(&picked) {
            self.pick_provider(picked.as_str(), cx);
            return Err(format!("{} is disabled in Settings → Providers", picked.label()));
        }
        if self.runtime.read(cx).has_turns() {
            self.pick_provider(picked.as_str(), cx);
            return Err(format!(
                "`setprovider:{id}` on a session with turns starts a new session on {} instead of swapping this one",
                picked.label()
            ));
        }
        self.pick_provider(picked.as_str(), cx);
        Ok(())
    }

    /// [`Self::step_setprovider`]'s `acp:<agent>` arm.
    fn step_setprovider_agent(&mut self, wanted: &str, cx: &mut Context<Self>) -> StepResult {
        let catalog = crate::runtime::acp_agents().ok_or("there is no agent configuration")?;
        let agent = catalog
            .list()
            .into_iter()
            .find(|agent| agent.id() == wanted || agent.name.eq_ignore_ascii_case(wanted))
            .ok_or_else(|| format!("no configured agent is called `{wanted}`"))?;
        let choice = format!("acp:{}", agent.id());
        if self.runtime.read(cx).provider_choice_id() == choice {
            return Ok(());
        }
        let had_turns = self.runtime.read(cx).has_turns();
        self.pick_provider(&choice, cx);
        if had_turns {
            return Err(format!(
                "`setprovider:acp:{wanted}` on a session with turns asks to hand off to {} instead of swapping this one",
                agent.name
            ));
        }
        Ok(())
    }

    /// Press Enter and track its own provider acknowledgement. Holds
    /// return before dispatch, even when Enter temporarily clears the draft.
    pub(crate) fn step_submit(&mut self, expect_refusal: bool, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        self.apply_restored_prompt(window, cx);
        let rt = self.runtime.read(cx);
        if expect_refusal {
            let id = rt.session_id.rsplit('.').next().unwrap_or_default();
            if !(crate::runtime::lanes_scripted() && (id == "s-scripted" || id.starts_with("s-scripted-"))) {
                return Err("submit-refused requires a scripted provider lane".into());
            }
        }
        if self.composer.read(cx).value().trim().is_empty() && !rt.carries_a_message() {
            return Err("the composer holds nothing to send".into());
        }
        if let Some(reason) = rt.step_lane_refusal() {
            return Err(reason);
        }

        let (reply, completion) = futures::channel::oneshot::channel();
        self.runtime.update(cx, |rt, _| {
            rt.probe.submit_reply = Some((reply, expect_refusal));
        });
        self.send(window, cx);
        self.runtime.update(cx, |rt, _| {
            if rt.probe.submit_reply.take().is_some() {
                let reason = rt.notices.billing_hold.as_ref().map(|hold| hold.text.as_str())
                    .or_else(|| rt.notices.banner_text()).unwrap_or("the send was held back");
                return Err(reason.to_owned());
            }
            rt.probe.submit_completion = Some(completion);
            Ok(())
        })
    }

    pub(crate) fn take_submit_completion(&mut self, cx: &mut Context<Self>) -> Option<crate::steps::StepCompletion> {
        self.runtime.update(cx, |rt, _| rt.probe.submit_completion.take())
    }

    /// `seteffort:<level>`: the effort picker's menu row as a verb —
    /// the same [`SessionView::pick_effort`] Enter calls, so the chip
    /// reads the pick at once. `default` (or empty) clears to the
    /// Default row. An unknown spelling fails and changes nothing.
    pub(crate) fn step_seteffort(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        let level = rest.trim();
        if level.is_empty() || level.eq_ignore_ascii_case("default") {
            self.pick_effort(None, cx);
            return Ok(());
        }
        let effort = crate::projects::parse_effort(level)
            .or_else(|| crate::projects::parse_effort(&level.to_lowercase()))
            .ok_or_else(|| format!("unknown reasoning effort `{rest}`"))?;
        self.pick_effort(Some(effort), cx);
        Ok(())
    }

    /// `choose:<n>`: the n-th choice of the newest pending approval, 1-based,
    /// exactly as the digits on the card are. With no muse card pending, a
    /// parked provider tap answers to the same digits (V1) — the newest
    /// undecided one, in the card's own choice order. Taps take no
    /// feedback, so the press decides at once. A choice that takes feedback
    /// opens its field on the first press (the second sends). Fails on a
    /// payload that is not a number, with no approval pending, or a number
    /// past the card's choices.
    pub(crate) fn step_choose(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        let n = rest.trim().parse::<usize>().map_err(|_| format!("`{rest}` is not a choice number"))?;
        self.choose(n, window, cx)
    }

    /// `feedback:<text>`: type into whichever field is open — an approval's
    /// feedback or a question's clarification — without sending it. Fails
    /// when neither field is open: the text would land in a field nobody
    /// sees.
    pub(crate) fn step_feedback(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        let field = if self.feedback_open.is_some() {
            self.feedback.clone()
        } else if self.clarify_open.is_some() {
            self.clarify.clone()
        } else {
            return Err("no feedback or clarification field is open".into());
        };
        field.update(cx, |state, cx| state.set_value(rest.to_owned(), window, cx));
        cx.notify();
        Ok(())
    }
}

impl SessionRuntime {
    /// Why a question command would be refused here: the provider does not
    /// offer questions, or there is no provider lane to carry the answer.
    fn step_questions_refusal(&self) -> Option<String> {
        if !crate::providers::capability_state(self.provider_kind(), provider::Capability::Questions).allows_attempt()
        {
            return Some(self.questions_gate().unwrap_or_else(|| "questions are not available on this provider".into()));
        }
        self.step_lane_refusal()
    }
}

impl SessionView {
    /// `answer:<label>` / `answers:<a|b>`: pick options on the newest question
    /// and send them. Fails, picking nothing, with no question pending, no
    /// label given, or a label the question does not offer; fails after the
    /// attempt when the answer is refused (no questions capability, no
    /// lane).
    pub(crate) fn step_answer(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        let (block_id, labels) = self.runtime.read(cx).newest_pending_question().ok_or("no question is pending")?;
        let wanted: Vec<&str> = rest.split('|').map(str::trim).filter(|s| !s.is_empty()).collect();
        if wanted.is_empty() {
            return Err("no option label given".into());
        }
        let mut indices = Vec::new();
        for label in &wanted {
            let index = labels
                .iter()
                .position(|l| l == label)
                .ok_or_else(|| format!("no option labelled `{label}`; the options are {}", labels.join(", ")))?;
            indices.push(index);
        }
        let refusal = self.runtime.read(cx).step_questions_refusal();
        for index in indices {
            self.select_option(block_id.clone(), index, window, cx);
        }
        self.answer_question(block_id, window, cx);
        refusal.map_or(Ok(()), Err)
    }

    /// `answer-draft:<text>`: type into the field the newest question's card
    /// carries, sending nothing. Fails with no question pending, or when the
    /// field is on no card or another one.
    pub(crate) fn step_answer_draft(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        let (block_id, _) = self.runtime.read(cx).newest_pending_question().ok_or("no question is pending")?;
        if self.open_clarify(cx).as_ref() != Some(&block_id) {
            return Err("the newest question's card has no text field".into());
        }
        self.clarify.update(cx, |state, cx| state.set_value(rest.to_owned(), window, cx));
        self.hold_clarify(cx);
        Ok(())
    }

    /// `clarify:<text>`: with no text this only opens the field, which is what
    /// a screenshot of the open field wants; with text it opens, fills and
    /// sends, which is what the round-trip wants. Fails with no question
    /// pending, and when a send is refused (no questions capability, no
    /// lane).
    pub(crate) fn step_clarify(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        let (block_id, _) = self.runtime.read(cx).newest_pending_question().ok_or("no question is pending")?;
        self.clarify_open = Some(block_id.clone());
        self.clarify.update(cx, |state, cx| state.set_value(rest.to_owned(), window, cx));
        if rest.trim().is_empty() {
            cx.notify();
            return Ok(());
        }
        let refusal = self.runtime.read(cx).step_questions_refusal();
        self.send_clarification(&block_id, window, cx);
        refusal.map_or(Ok(()), Err)
    }

    /// `preview:<n>`: toggle the n-th option's preview on the newest
    /// question, 0-based. Fails on a payload that is not a number, with no
    /// question pending, or an index past its options.
    pub(crate) fn step_preview(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        let n = rest.trim().parse::<usize>().map_err(|_| format!("`{rest}` is not an option index"))?;
        let (block_id, labels) = self.runtime.read(cx).newest_pending_question().ok_or("no question is pending")?;
        if n >= labels.len() {
            return Err(format!("the question has {} options; there is no option {n}", labels.len()));
        }
        self.toggle_preview(block_id, n, cx);
        Ok(())
    }

    /// `select:<label>`: pick without sending, for a capture of a half-answered
    /// card. Fails with no question pending or a label it does not offer.
    pub(crate) fn step_select(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> StepResult {
        let (block_id, labels) = self.runtime.read(cx).newest_pending_question().ok_or("no question is pending")?;
        let index = labels
            .iter()
            .position(|l| l == rest)
            .ok_or_else(|| format!("no option labelled `{rest}`; the options are {}", labels.join(", ")))?;
        self.select_option(block_id, index, window, cx);
        Ok(())
    }

    /// `skip`: decline the newest question. Fails with no question pending,
    /// and when the decline is refused (no questions capability, no lane).
    pub(crate) fn step_skip(&mut self, cx: &mut Context<Self>) -> StepResult {
        let (block_id, _) = self.runtime.read(cx).newest_pending_question().ok_or("no question is pending")?;
        let refusal = self.runtime.read(cx).step_questions_refusal();
        self.runtime.update(cx, |rt, cx| rt.skip_question(block_id, cx));
        refusal.map_or(Ok(()), Err)
    }

    /// `top`: jump to the head of the transcript without touching the pointer.
    pub(crate) fn step_top(&mut self, cx: &mut Context<Self>) -> StepResult {
        self.jump_list(super::ListJump::Row(0), cx);
        Ok(())
    }

    /// `end`: jump to the tail of the transcript.
    pub(crate) fn step_end(&mut self, cx: &mut Context<Self>) -> StepResult {
        self.jump_list(super::ListJump::End, cx);
        Ok(())
    }

    /// `mid`: jump to the middle of the transcript.
    pub(crate) fn step_mid(&mut self, cx: &mut Context<Self>) -> StepResult {
        let mid = self.list.list_len / 2;
        self.jump_list(super::ListJump::Row(mid), cx);
        Ok(())
    }

    /// `bench:<n>`: the frame-stats driver — N back-to-back frames so
    /// `BAAZ_FRAME_STATS` percentiles have samples on a static replay,
    /// which would otherwise idle after a few frames. An empty payload is
    /// 240 frames; one that is not a number fails.
    pub(crate) fn step_bench(&mut self, rest: &str, cx: &mut Context<Self>) -> StepResult {
        let n: usize = match rest.trim() {
            "" => 240,
            n => n.parse().map_err(|_| format!("`{rest}` is not a frame count"))?,
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            for _ in 0..n {
                cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        }));
        Ok(())
    }
}

impl SessionRuntime {
    /// `retry`: retry the newest failed turn. Fails during automatic retry, when no turn failed, or
    /// when this app does not remember what the failed turn sent (a turn
    /// that arrived through a backfill), so there is nothing to resend.
    pub(crate) fn step_retry(&mut self, cx: &mut Context<Self>) -> StepResult {
        if self.provider_retrying() {
            return Err("the provider is already retrying".into());
        }
        let turn_id = self.newest_failed_turn().ok_or("no failed turn to retry")?;
        if self.remembered_text(&turn_id).is_none() {
            return Err(format!("the failed turn `{turn_id}` was not sent from here; nothing to resend"));
        }
        self.retry_turn(turn_id, cx);
        Ok(())
    }
}

impl SessionRuntime {
    /// The newest turn that ended in an error card, for `--steps retry`.
    pub(super) fn newest_failed_turn(&self) -> Option<String> {
        let session = self.session()?;
        session.turns.iter().rev().find_map(|turn| {
            turn.blocks()
                .iter()
                .any(|block| matches!(block, Block::Error { .. }))
                .then(|| turn.id().to_owned())
        })
    }
}
