//! The single sink for [`SessionEvent`]s: what a session view tells the
//! root (rows, records, usage, titles, bylines, handoffs).
//!
//! Part of [`Harness`]; see [`crate::app`] for what the entity owns.

use crate::tier::Tier;
use super::*;

impl Harness {
    /// What a session cannot decide for itself.
    pub(in crate::app) fn on_session_event(
        &mut self,
        runtime: Entity<SessionRuntime>,
        event: &SessionEvent,
        cx: &mut Context<Self>,
    ) {
        // Refresh the completed-task tab sweep when session activity changes.
        self.close_done_task_tabs(cx);
        match event {
            SessionEvent::Dialog { title, detail } => {
                self.set_dialog(cx, Dialog {
                    title: title.clone(),
                    detail: detail.clone(),
                    kind: DialogKind::Error,
                    primary: "Dismiss",
                    action: DialogAction::Dismiss,
                    archive_target: None,
                });
            }
            // A typed credential failure from any provider (Claude Code's
            // `authentication_failed`, Codex's `unauthorized`/401, Muse's
            // refusal): the one quiet banner above the composer, and a
            // re-probe so every surface agrees (D5 B5). No dialog.
            SessionEvent::SignedOut => {
                let id = runtime.read(cx).provider_kind();
                self.provider_model.update(cx, |model, cx| model.raise_typed_signed_out(id, cx));
                crate::provider_status::reprobe_provider(id);
            }
            // The session found its folder gone at
            // a send or a lost child: mark it (missing, or landed).
            SessionEvent::FolderGone => {
                let session_id = runtime.read(cx).session_id.clone();
                self.check_session_folder(&session_id, cx);
            }
            // The child's exit already reached the hub's connection stream,
            // whose handler owns the reconnect.
            // A destination that errors out before it acknowledged the pack
            // never sends `HandoffPackFailed`: fail its still-Prepared run
            // here, so the links roll back instead of lingering with it.
            // The lane's child died twice in a row (docs/71 §2): the view
            // grows its own lost banner into the typed failure, under its
            // transcript; the window only notes it.
            SessionEvent::ChildFailed { message, stderr_excerpt } => {
                let session_id = runtime.read(cx).session_id.clone();
                crate::baaz_log!(
                    "session {session_id}: the agent died twice in a row ({message}; {} stderr lines)",
                    stderr_excerpt.len()
                );
                // Once Baaz stops restarting the child, the row reads
                // `Failed` until a turn succeeds again.
                let message = message.clone();
                self.record_turn_outcome(&session_id, true, Some(&message), false, cx);
            }
            // The grown lost banner's typed action: the D5 flow of that
            // name for this session's provider.
            SessionEvent::FailureAction(action) => {
                let provider = runtime.read(cx).provider_kind();
                let action = *action;
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.run_failure_action(provider, action, window, cx);
                    });
                }));
            }
            // A lane's turn ended: its row's "Failed" follows the outcome,
            // for every provider (docs/71 §6).
            SessionEvent::ProviderTurnOutcome { session_id, failed, error, stopped } => {
                let (session_id, failed, error, stopped) = (session_id.clone(), *failed, error.clone(), *stopped);
                self.record_turn_outcome(&session_id, failed, error.as_deref(), stopped, cx);
                // A model the account cannot use leaves
                // the menu of every session on this provider.
                let refused = failed.then(|| error.as_deref().and_then(crate::session::refused_model_in)).flatten();
                if let Some(model) = refused {
                    let provider = runtime.read(cx).provider_kind();
                    if crate::session::note_refused_model(provider, &model) {
                        crate::baaz_log!("model menu: {} refused {model}; it leaves the menu", provider.as_str());
                        for live in self.registry.live(self.active.as_ref()) {
                            let rt = live.read(cx).runtime().clone();
                            if rt.read(cx).provider_kind() == provider {
                                rt.update(cx, |rt, cx| rt.drop_refused_models(cx));
                            }
                        }
                    }
                }
                if failed {
                    self.lead_turn_failed(&session_id, cx);
                    self.goal_turn_failed(runtime.clone(), error.as_deref(), cx);
                    // A turn that failed on a missing
                    // path reads as the folder's, never a crash.
                    self.check_session_folder(&session_id, cx);
                }
            }
            SessionEvent::Closed => {
                let closed_id = runtime.read(cx).session_id.clone();
                self.fail_handoff_for_lost_destination(
                    &closed_id,
                    "the destination session closed before it acknowledged the pack".to_owned(),
                    cx,
                );
            }
            // The backfill's first page applied: pin the tail while later
            // pages land. Anything but the open view is a parked chain
            // warming the cache, and its own completion already pinned it.
            SessionEvent::HistoryReady => {
                let opened = runtime.read(cx).session_id.clone();
                self.catch_up_session(&opened, cx);
                if let Some(view) = self.active.clone().filter(|active| *active.read(cx).runtime() == runtime) {
                    view.update(cx, |view, cx| view.follow_tail(cx));
                    let session_id = runtime.read(cx).session_id.clone();
                    self.mark_read(&session_id, cx);
                }
            }
            // A question put up while its pages came in may have been missed.
            SessionEvent::HistoryRead => {
                let opened = runtime.read(cx).session_id.clone();
                self.catch_up_session(&opened, cx);
            }
            // The open session was read to its end. While another
            // app is in front it only followed its own tail: coming back
            // reads it (`read_on_return`).
            SessionEvent::SeenToEnd => {
                if crate::attention::person_is_here() && self.active.as_ref().is_some_and(|active| *active.read(cx).runtime() == runtime) {
                    let session_id = runtime.read(cx).session_id.clone();
                    self.mark_read(&session_id, cx);
                }
            }
            // `/clear` is emitted from the session view with no window of its
            // own: reopen through the window the update provides, like the
            // fork path below does.
            SessionEvent::NewSession => {
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| this.new_session(window, cx));
                }));
            }
            // A provider lane's fork, minted by `ForkSession`: connect a
            // fresh child on the same provider and resume the fork there,
            // opening it as a new lane view — the source view's lane is
            // never disturbed.
            SessionEvent::ForkedOnProvider { session_id, provider, workspace, origin } => {
                // With no worktree of its own the branch shares its source's
                // folder, not the current project's.
                let shared = Some(runtime.read(cx).workspace_path().to_owned()).filter(|folder| !folder.is_empty());
                let (session_id, provider, folder, origin) = (session_id.clone(), *provider, workspace.clone().or(shared), origin.clone());
                // The fork has seen what its source saw of the
                // project's memory index.
                baaz_core::memory::copy_mark(&crate::store::support_dir(), &runtime.read(cx).session_id, &session_id);
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| {
                        let workspace = folder.unwrap_or_else(|| this.workspace(cx));
                        this.open_forked_on_provider(provider, session_id, workspace, origin, window, cx);
                    });
                }));
            }
            // A provider lane admitted a turn: the row goes visible now
            // (titled from the prompt when it carries no name of its own),
            // the session may earn a generated title, and the record moves
            // to now — the lane's `turn/started`.
            SessionEvent::ProviderTurnAccepted { session_id, prompt, turn_id, .. } => {
                // A turn the person sent: its agent's desktop calls run again.
                self.terminal_service.desktop_turn_began(session_id);
                self.on_turn_accepted(runtime, session_id, prompt, turn_id, cx)
            }
            // A provider lane landed or settled an approval card: the
            // row re-reads the open view's pending words, so it stands
            // on the needs-you state while the approval waits.
            // The reply is whole and the provider is only saving memories:
            // the row stops reading `Working`. Titles and bylines still wait
            // for the turn's own settle.
            // The row's change notifies the list (`invalidate_row`); the
            // view redraws on the runtime's own event for the same change.
            SessionEvent::ReplyComplete { session_id } => self.sync_row_live(session_id, false, cx),
            SessionEvent::TurnBegan { session_id } => {
                // A turn the agent began itself: likewise.
                self.terminal_service.desktop_turn_began(session_id);
                self.sync_row_live(session_id, true, cx);
            }
            SessionEvent::ProviderApprovalsChanged { session_id } => {
                self.sync_row_live(session_id, false, cx);
                // A worker's card or tap reaches its lead's row.
                self.worker_attention_changed(session_id, cx);
            }
            // A provider lane settled a turn: the free byline lands, the
            // ledger gains its tagged row, and the record counts the turn —
            // the lane's `turn/completed`.
            SessionEvent::DigestDue { session_id } => self.run_digest(session_id.clone(), runtime.clone(), cx),
            SessionEvent::ProviderTurnFinished { session_id, turn_id, meta } => {
                self.note_memory_uses(runtime.clone(), cx);
                self.close_stop_confirm(session_id, turn_id, cx);
                self.session_turn_settled(session_id, cx);
                // The folder may be free again; read once this turn's
                // own state has settled.
                let this = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = this.update(cx, |this, cx| this.clear_shared_folder_warnings(cx));
                });
                // A browser hand-over the turn asked for
                // ends with it; the terminal pump's next pass sees the changed
                // activity print and redraws the line.
                self.terminal_service.page_tools.end_asks_of(session_id);
                // The apps its agent was using are free for other sessions.
                self.terminal_service.end_desktop_of(session_id);
                self.terminal_service.page_tools.end_wide_pages_of(session_id, cx);
                // The files on screen are what the
                // turn left, whether or not a file event came.
                if self.active.as_ref().is_some_and(|view| *view.read(cx).runtime() == runtime) {
                    self.with_right_pane(cx, |pane, cx| pane.follow_turn_end(cx));
                }
                self.settle_turns(runtime, session_id, &[(turn_id.clone(), meta.clone())], cx);
            }
            // A reopen's replayed history: the same settle, once for the
            // whole batch.
            SessionEvent::HistoryReplayed { session_id, turns } => self.settle_turns(runtime, session_id, turns, cx),
            SessionEvent::Logout => self.logout(cx),
            // "Enable" on a disabled-provider banner: Settings on the
            // Providers page, where the switch lives.
            SessionEvent::OpenProviders => self.open_providers(cx),
            // "Run in a worktree" on the shared-folder warning.
            // "Locate…" on the missing-folder banner.
            SessionEvent::LocateFolder => self.locate_session_folder(runtime.clone(), cx),
            SessionEvent::RunInWorktree => {
                if let Err(why) = self.move_draft_worktree_when_open(runtime.clone(), true, cx) {
                    crate::baaz_log!("worktree: run in a worktree refused ({why})");
                    self.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't move to a worktree", why, cx));
                }
            }
            // The new-session row: the folder picker's rows,
            // its pick, and the worktree toggle.
            SessionEvent::FolderMenu => {
                if let Some(view) = self.active.clone().filter(|view| view.read(cx).runtime() == &runtime) {
                    if let Err(why) = self.open_folder_menu(&view, cx) {
                        crate::baaz_log!("new-session row: folder menu refused ({why})");
                    }
                }
            }
            SessionEvent::FolderPicked { pick } => self.on_folder_pick(runtime, pick, cx),
            SessionEvent::ToggleWorktree => self.on_toggle_worktree(runtime, cx),
            SessionEvent::Status { detail } => {
                // What the login is entitled to belongs at the top of
                // `/status`: it is the first thing that decides
                // what the next turn costs.
                // The session's own provider: the
                // billing tier is the Muse login's; every other provider
                // names its own sign-in.
                let provider = runtime.read(cx).provider_kind();
                let plan = if provider.has(provider::ProviderTrait::BillingTier) {
                    self.provider_model.read(cx).tier.as_ref().map(Tier::status_lines).unwrap_or_else(|| "Plan: probing\u{2026}".to_owned())
                } else {
                    account_line(self.provider_statuses(cx), provider)
                };
                self.set_dialog(cx, Dialog {
                    title: "Session status".into(),
                    detail: format!("{plan}\n\n{detail}"),
                    kind: DialogKind::Info,
                    primary: "Done",
                    action: DialogAction::Dismiss,
                    archive_target: None,
                });
                // `/status` is a person asking; take the reading again behind
                // the dialog rather than serving a cache they just doubted.
                // Only where the plan line is this provider's.
                if provider.has(provider::ProviderTrait::BillingTier) {
                    self.probe_tier(true, cx);
                }
            }
            // The hold's "Check again": the provider with a
            // billing tier re-runs its probe; any other re-reads its sign-in.
            SessionEvent::BillingRecheck => {
                let id = runtime.read(cx).provider_kind();
                if id.has(provider::ProviderTrait::BillingTier) {
                    self.probe_tier(true, cx);
                } else {
                    crate::provider_status::reprobe_provider(id);
                }
            }
            SessionEvent::Rename { name } => {
                let session_id = runtime.read(cx).session_id.clone();
                self.rename_session(session_id, name.clone(), cx);
            }
            // The person picked a model, effort or approval mode in a
            // session: it becomes the last pick on that provider, so the
            // next session on it — in any project — starts with it; the
            // mode is also the session's project's own for that provider
            // Scripted `setmodel:` /
            // `setmode:` steps and plan-mode toggles never emit these, so
            // scripted and transient choices stay out of the defaults.
            SessionEvent::ModelSelected { model_id } => {
                let provider = runtime.read(cx).provider_kind();
                self.note_pick(|defaults| {
                    defaults.note_model(provider.as_str(), model_id);
                }, cx);
            }
            SessionEvent::EffortSelected { effort } => {
                let provider = runtime.read(cx).provider_kind();
                self.note_pick(|defaults| {
                    defaults.note_effort(provider.as_str(), effort.clone());
                }, cx);
                self.keep_picks(&runtime, None, cx);
            }
            SessionEvent::StandingChanged => self.keep_picks(&runtime, None, cx),
            SessionEvent::ModeSelected { mode } => {
                let (provider, workspace) = {
                    let rt = runtime.read(cx);
                    (rt.provider_kind(), rt.workspace_path().to_owned())
                };
                let mode = *mode;
                self.session_list.update(cx, |list, _| list.projects.note_mode(Some(&workspace), provider.as_str(), mode));
                crate::projects::write(&self.session_list.read(cx).projects);
                self.keep_picks(&runtime, Some(mode), cx);
            }
            // A fresh session's composer chip picked another provider:
            // nothing was ever sent, so the pick becomes the default and a
            // new session starts on it — on the provider lane when the pick
            // is not muse. Y2b: the old view stays active and drawn (composer
            // locked, chip already on the pick) until the replacement
            // activates in the same update — no empty-state frame between.
            SessionEvent::SwitchProvider { provider } => self.on_switch_provider(runtime, provider, cx),
            SessionEvent::PickAgent { agent } => {
                if runtime.read(cx).has_turns() {
                    self.show_agent_handoff_confirm(runtime.read(cx).session_id.clone(), agent.clone(), cx);
                } else {
                    let (mode, effort) = runtime.read(cx).draft_settings();
                    // An ACP agent or a Claude account (docs/93).
                    let lane = crate::providers::choice_lane(agent);
                    self.replace_unsent_draft(runtime, lane, (mode, effort, None), Some(agent.clone()), cx);
                }
            }
            // A model picked before the first turn on a provider whose
            // thread takes its model at its start: the same retire-and-
            // replace, on the same provider, opening on the pick.
            SessionEvent::RestartOnModel { model } => self.on_restart_on_model(runtime, model, cx),
            // "Hand off to X…" on a session with turns: the lossy
            // re-prompt (see `crate::handoff`). The dialog (or the step
            // verb's headless flag) decides whether a confirm comes
            // first; opening the destination needs a window, so both
            // rejoin through one like the paths above.
            SessionEvent::HandoffRequested { provider, headless } => {
                let (source, provider, headless) =
                    (runtime.read(cx).session_id.clone(), *provider, *headless);
                if headless {
                    self.tasks.push(cx.spawn(async move |this, cx| {
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.start_handoff(source, provider, window, cx)
                        });
                    }));
                } else {
                    self.show_handoff_confirm(source, provider, cx);
                }
            }
            // "Open the new session" on a handoff card: show the destination
            // (the chain head, so the redirect is a no-op). Rejoins through
            // a window like the rename path above.
            SessionEvent::HandoffOpenSession { destination } => {
                let destination = destination.clone();
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| this.resume(destination, window, cx));
                }));
            }
            SessionEvent::OpenFound { session, query, copy } => {
                let (session, query, copy) = (session.clone(), query.clone(), copy.clone());
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| this.open_found(&session, &query, copy.as_deref(), window, cx));
                }));
            }
            // "Open the source session" on a fallback divider: show the
            // retired source read-only, bypassing the head redirect.
            SessionEvent::HandoffOpenSource { source } => {
                let source = source.clone();
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.resume_source_read_only(source, window, cx)
                    });
                }));
            }
            // "Cancel" on a handoff card: abort while cancellable,
            // shutting the opened destination down.
            SessionEvent::HandoffCancel { card_id } => {
                let (source, card_id) = (runtime.read(cx).session_id.clone(), card_id.clone());
                self.cancel_handoff(&source, &card_id, cx);
            }
            // The pack's submit ack on the destination: the run holding
            // that destination advances, epoch-fenced.
            SessionEvent::HandoffPackAccepted { session_id } => {
                self.acknowledge_handoff(session_id.clone(), cx);
            }
            // The pack never landed: the run fails, the source stays usable.
            SessionEvent::HandoffPackFailed { session_id, reason } => {
                self.fail_handoff(session_id.clone(), reason.clone(), cx);
            }
            SessionEvent::RenameStart => {
                let session_id = runtime.read(cx).session_id.clone();
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| this.start_rename(session_id, window, cx));
                }));
            }
            SessionEvent::Archive => {
                // The row's id (a chain's head), as the row menu archives it.
                let session_id = self.chain_head(&runtime.read(cx).session_id.clone(), cx);
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| this.archive_session(session_id, Some(window), cx));
                }));
            }
            SessionEvent::ToggleEmpty => {
                let shown = self.session_list.update(cx, |list, _| {
                    list.show_empty = !list.show_empty;
                    list.show_empty
                });
                self.invalidate_list(cx);
                // With none to show the sidebar looks the same either way.
                let word = if shown { "Empty sessions are shown" } else { "Empty sessions are hidden" };
                self.overlays.update(cx, |overlays, cx| overlays.toast(word, "Type /empty again to switch back.", cx));
            }
            SessionEvent::Resume => self.open_palette(PaletteKind::Resume, cx),
            SessionEvent::ForkPicker => self.open_palette(PaletteKind::Fork, cx),
            SessionEvent::Projects => {
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| this.open_projects(false, window, cx));
                }));
            }
            SessionEvent::Search => {
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| this.open_search(window, cx));
                }));
            }
            // Rejoins through a window the way the paths above do; the event
            // carries no window of its own.
            SessionEvent::WindowCommand(command) => {
                let command = *command;
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.run_window_command(command, window, cx);
                    });
                }));
            }
            // A transcript skill row's tap (D63): open the Skills page on
            // that skill. The open re-lists behind the previous catalog, so
            // the selection lands on what the page already shows.
            SessionEvent::OpenSkill { name } => {
                let name = name.clone();
                self.open_skills(cx);
                self.with_skills_page(cx, |page, cx| page.select_skill(name, cx));
            }
            // A transcript or terminal link (B9): `http(s)` opens in
            // Baaz's Browser pane (the navigation lands on the next
            // render); anything external rides the system browser.
            SessionEvent::OpenUrl { url, external } => {
                if *external {
                    cx.open_url(url);
                } else {
                    self.open_url_in_browser(url.clone(), cx);
                }
            }
            // A transcript path link (B9): the existence check runs off
            // the UI thread, and the reveal lands through the Files pane's
            // own path — folders select and scroll, files preview banded.
            SessionEvent::RevealPath { abs, highlight } => {
                let abs = abs.clone();
                let highlight = highlight.clone();
                let root = self.right_project(cx).map(|(root, _)| root)
                    .unwrap_or_else(|| std::path::PathBuf::from(runtime.read(cx).workspace_path()));
                // A path written against another folder than the workspace's
                // root: looked for beside the files the session touched.
                let workspace = std::path::PathBuf::from(runtime.read(cx).workspace_path());
                let touched = runtime.read(cx).session().map(|session| crate::transcript::session_named_paths(&session.turns)).unwrap_or_default();
                let listed: Vec<String> = self.overlays.read(cx).files_for(runtime.read(cx).workspace_path()).iter().map(|file| file.path.clone()).collect();
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let (root, link) = cx.background_executor().spawn(async move {
                        let abs = if abs.exists() { abs } else { crate::session::render::find_named(&workspace, &abs, &touched, &listed).unwrap_or(abs) };
                        let link = crate::right::TranscriptLink::resolve(&root, &abs);
                        (root, link)
                    }).await;
                    let _ = this.update(cx, |this: &mut Self, cx| this.reveal_transcript_link(&root, link, highlight, cx));
                }));
            }
            // The views the transcript opens.
            SessionEvent::OpenOutput(out) => self.open_tool_output(out.clone(), cx),
            SessionEvent::OpenImage(path) => self.show_image(path.clone(), cx),
            // The chip opens Changes on that
            // turn's own diff (its checkpoints), its files open, scrolled
            // to, flashing once.
            SessionEvent::OpenTurnChanges { turn_id } => {
                let files = self.active.as_ref().map(|view| view.read(cx).rt(cx).turn_edits(turn_id)).unwrap_or_default();
                self.open_turn_changes(turn_id, files, cx);
            }
            // A turn's checkpoint refs landed: an open Changes screen on
            // that session offers its scopes.
            SessionEvent::CheckpointTaken { session_id } => {
                let session_id = session_id.clone();
                self.with_right_pane(cx, |pane, cx| pane.note_checkpoints(&session_id, cx));
            }
            // Undo: the confirm, then the toast.
            SessionEvent::UndoConfirm { session_id, seq, title, detail, primary } => {
                self.open_undo_confirm(session_id, *seq, title, detail, primary, cx);
            }
            SessionEvent::UndoLanded { session_id, title, body, undo } => {
                self.undo_landed(session_id, title, body, *undo, cx);
            }
            // the Workers block's ↗.
            SessionEvent::OpenWorker { worker } => {
                self.open_worker_beside(worker, cx);
            }
            SessionEvent::ShowScreens { task } => self.show_screens(task, cx),
            // the person answered a worker's question, or skipped it.
            SessionEvent::EscalationAnswered { task_id, card_id, answer } => {
                self.escalation_answered(task_id, card_id, answer.as_deref(), cx);
            }
            SessionEvent::DraftChanged => self.draft_changed(cx),
            // A person's Stop in a worker stops its task.
            SessionEvent::PersonStopped { session_id } => {
                self.lead_stopped(session_id);
                self.worker_stopped_by_person(session_id, cx);
            }
            SessionEvent::ConfirmStop { session_id, turn, workers } => self.open_stop_confirm(session_id, turn.as_deref(), *workers, cx),
            // Baaz judges the goal turn; 15.5: keep-awake
            // follows every goal change.
            SessionEvent::GoalTurnEnded => self.goal_turn_ended(runtime.clone(), cx),
            // a branch landed.
            SessionEvent::BranchIntoWorktree { message, through, folder, key, edit } => {
                self.branch_into_worktree(runtime.clone(), crate::branches::BranchAt { message: message.clone(), through: through.clone(), edit: *edit }, folder.clone(), key.clone(), cx)
            }
            SessionEvent::GoalChanged => self.update_keep_awake(cx),
        }
        cx.notify();
    }

    /// A provider lane admitted a turn: the row goes visible now
    /// (titled from the prompt when it carries no name of its own),
    /// the session may earn a generated title, and the record moves
    /// to now — the lane's `turn/started`.
    /// The mode a person's new session starts working in
    /// is the last one used on its provider, so the next draft there starts in
    /// it — also when nobody picked it on this provider: a draft switched to
    /// another provider carries its mode along. Not a worker's or a background
    /// session's, and not the Ask a model without Auto fell back to.
    fn note_mode_used(&mut self, runtime: &Entity<SessionRuntime>, cx: &mut Context<Self>) {
        let drawn = self.active.as_ref().is_some_and(|view| view.read(cx).runtime() == runtime);
        let (provider, workspace, mode) = {
            let rt = runtime.read(cx);
            (rt.provider_kind(), rt.workspace_path().to_owned(), rt.chosen_mode())
        };
        let Some(mode) = mode.filter(|_| drawn && self.args.approval_mode.is_none()) else { return };
        let projects = &self.session_list.read(cx).projects;
        if projects.picks(projects.resolve(Some(&workspace), None)).mode_for(provider.as_str()).unwrap_or_default() == mode {
            return;
        }
        self.session_list.update(cx, |list, _| list.projects.note_mode(Some(&workspace), provider.as_str(), mode));
        crate::projects::write(&self.session_list.read(cx).projects);
    }

    /// The mode (with plan mode over it) and effort the session stands in, kept on its own row:
    /// what it reopens in, whatever its project's other sessions are put in
    /// meanwhile. Nothing for an unsent draft: its first turn keeps them.
    /// `picked` is a mode just asked for, which the provider has not reported
    /// yet.
    pub(super) fn keep_picks(&mut self, runtime: &Entity<SessionRuntime>, picked: Option<aui_protocol::PermissionMode>, cx: &mut Context<Self>) {
        let (id, mode, effort) = {
            let rt = runtime.read(cx);
            let mode = crate::projects::standing_name(picked.unwrap_or_else(|| rt.standing_mode()), rt.plan_mode());
            (rt.session_id.clone(), mode, crate::projects::effort_string(rt.draft_settings().1))
        };
        if self.open_state.unsent.contains(&id) {
            return;
        }
        let changed = self.session_list.update(cx, |list, _| {
            let meta = list.overrides.entry(id).or_default();
            let mode = Some(mode);
            let changed = (&meta.mode, &meta.effort) != (&mode, &effort);
            (meta.mode, meta.effort) = (mode, effort);
            changed
        });
        // No row shows either: the store is written and nothing rejoins.
        if changed {
            crate::sessions::save(&self.session_list.read(cx).overrides);
        }
    }

    fn on_turn_accepted(&mut self, runtime: Entity<SessionRuntime>, session_id: &str, prompt: &str, turn_id: &str, cx: &mut Context<Self>) {
        // Every provider's turn, Muse's included: rows,
        // titles and drafts follow the view's own lane.
        let provider_kind = runtime.read(cx).provider_kind();
        let (session_id, prompt, turn_id) =
            (session_id.to_owned(), prompt.to_owned(), turn_id.to_owned());
        // A turn that started is a session made real: it is no
        // draft any more, whether it already had a row or not.
        if self.open_state.unsent.contains(&session_id) {
            self.note_mode_used(&runtime, cx);
        }
        self.open_state.admit_turn(&session_id);
        self.keep_picks(&runtime, None, cx);
        // a settled worker that gets a new message (a
        // comment on its diff, a correction) is working on its task again,
        // also one opened by hand after a restart.
        if self.registry.orchestra.workers.contains_key(&session_id) || self.session_list.read(cx).worker_leads.contains_key(&session_id) {
            // Not Baaz's own words: a wake for the tasks it leads itself is
            // no fix, and what Baaz sends a worker has moved its task on.
            match baaz_core::origin::parse(&prompt) {
                Some((baaz_core::origin::Origin::Baaz, _)) => {}
                from => self.reopen_for_fix(&session_id, matches!(from, Some((baaz_core::origin::Origin::Session { .. }, _))), cx),
            }
        }
        self.lead_turn_began(&session_id, &prompt, cx);
        let handoff_dest =
            sidebar::is_handoff_dest(&session_id, &self.session_list.read(cx).overrides);
        // A handoff destination's first words are the pack, then the
        // person's next message on the same chain: neither is the
        // session's own first prompt (Y2a).
        let noted = !handoff_dest
            && self.session_list.update(cx, |list, _| {
                crate::provider_sessions::note_first_prompt(&list.provider_sessions, &mut list.overrides, &session_id, &prompt)
            });
        let touched =
            self.session_list.update(cx, |list, _| crate::provider_sessions::touch(&mut list.provider_sessions, &session_id));
        if touched || noted {
            self.persist_provider_sessions(cx);
        }
        // A generated title outranks the prompt, even on a retry
        // of a first turn that never settled (`send_title`).
        let title = sidebar::send_title(&session_id, Some(&prompt), &self.session_list.read(cx).overrides);
        if !self.session_list.read(cx).sessions.iter().any(|entry| entry.id == session_id) {
            // No row yet (a restart between the open and this
            // send): build it now, titled from the prompt — from
            // the record, or for a provider that lists its own
            // sessions, as a local row until the list shows it.
            self.merge_provider_rows(cx);
            if provider_kind.has(provider::ProviderTrait::NativeSessionList) {
                let project = self.session_list.read(cx).overrides.get(&session_id).and_then(|m| m.project.clone());
                let workspace = self.session_workspace(&session_id, cx);
                self.ensure_listed_row(&session_id, project, workspace, cx);
                // A handoff destination's rowless first turn is the
                // pack: the row carries the chain title (Y2a).
                if handoff_dest {
                    let label = sidebar::handoff_title_of(&session_id, &self.session_list.read(cx).overrides)
                        .map(|t| sidebar::one_line(&t));
                    if let Some(label) = label {
                        self.session_list.update(cx, |list, _| {
                            if let Some(entry) = list.sessions.iter_mut().find(|entry| entry.id == session_id) {
                                entry.label = label;
                            }
                        });
                    }
                }
            }
        }
        let born = self.session_list.update(cx, |list, _| {
            list.sessions
                .iter_mut()
                .find(|entry| entry.id == session_id)
                .is_some_and(|entry| sidebar::first_send_update(entry, title, crate::clock::now_local(), handoff_dest))
        });
        if born {
            self.invalidate_list(cx);
            // The row just went from invisible to visible: a
            // reveal armed when this session was opened may
            // already have given up on it (it was filtered as
            // empty), so re-arm it as an outside activation
            // does — only for the session this window has open.
            if self.active.as_ref().is_some_and(|view| view.read(cx).rt(cx).session_id == session_id) {
                let id = session_id.clone();
                self.sidebar_pane.update(cx, |pane, cx| pane.set_reveal(Some(id), false, cx));
            }
        }
        // A first send may earn a generated title: the same cheap
        // muse side session the muse lane uses — never a second
        // provider child.
        self.maybe_start_title(&session_id, Some(prompt), cx);
        self.title_from_transcript(&runtime, cx);
        // A late admission — the ack arriving after its turn
        // already finished — is bookkeeping only (row, record,
        // title above): the row declines it as a start and
        // re-reads the settled view instead of manufacturing a
        // fresh `Working · now` (W8c).
        let stale = runtime.read(cx).provider_turn_finished(&turn_id);
        self.sync_row_live(&session_id, !stale, cx);
        cx.notify();
    }

    /// A provider lane settled turns — the one it was running, or a
    /// reopen's replayed batch: the free byline lands, the ledger gains a
    /// tagged row per turn, and the record counts the exchanges — the
    /// lane's `turn/completed`. Everything past the ledger rows reads the
    /// fold after the whole batch, so it runs once per call, never once per
    /// replayed turn.
    fn settle_turns(
        &mut self,
        runtime: Entity<SessionRuntime>,
        session_id: &str,
        turns: &[(String, aui_protocol::TurnMeta)],
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "probe")]
        #[cfg(test)]
        SETTLES.with(|settles| settles.set(settles.get() + 1));
        let session_id = session_id.to_owned();
        // Every provider's turn, Muse's included: the
        // ledger row is tagged with its provider, and the row,
        // record and byline move here — one row, never a relist.
        let provider_kind = runtime.read(cx).provider_kind();
        let provider = provider_kind.as_str().to_owned();
        let cursor = runtime.read(cx).last_cursor();
        // A compaction is ledgered as one, and is nobody's
        // turn: it counts no exchange, lands no byline or title, and —
        // since only a person's turn moves those — leaves the row as it was.
        let compactions: std::collections::HashSet<String> = runtime
            .read(cx)
            .session()
            .map(|session| {
                session
                    .turns
                    .iter()
                    .filter(|turn| crate::provider_sessions::is_compaction_turn(turn))
                    .map(|turn| turn.id().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        // Record the same mode as the send guard. A provider's tier
        // takes precedence over the plan named by its sign-in.
        let billing = if provider_kind.has(provider::ProviderTrait::BillingTier) {
            baaz_core::billing::mode(provider_kind)
        } else {
            self.provider_statuses(cx).iter().find(|s| s.provider == provider_kind)
                .map(|s| s.auth.billing_mode()).unwrap_or_default()
        };
        let rows: Vec<_> = turns
            .iter()
            .map(|(turn_id, meta)| {
                let cursor = cursor.clone().unwrap_or_else(|| turn_id.clone());
                let row = crate::provider_sessions::ledger_row(&session_id, &provider, &cursor, turn_id, meta).with_billing(billing);
                if compactions.contains(turn_id) { row.as_compaction() } else { row }
            })
            .collect();
        // Fire-and-forget on the background executor, like the muse
        // lane's recorder: usage history is a ledger, not a feature
        // anything blocks on. The `(session_id, turn_id)` key makes
        // a replayed turn a no-op insert rather than a duplicate, and a
        // batch is one write.
        // Once a worker's turn is in the ledger, its lead's Workers block
        // re-reads what the workers spent (docs/95 8.2).
        let ledgered = session_id.clone();
        self.wire_call(cx, move || crate::usage::record_backfilled(&rows), move |this, (), cx| this.worker_attention_changed(&ledgered, cx));
        // Baaz's own transcript store: the session's turns
        // from the earliest settled one's ask on — only that tail is cloned
        // off the UI thread, and the store writes it when it already holds
        // everything before it (a reopen's replayed history settles from
        // the first turn, which is the import).
        if let Some(session) = runtime.read(cx).session() {
            let first = turns
                .iter()
                .filter_map(|(turn_id, _)| session.turns.iter().position(|turn| turn.id() == turn_id))
                .min();
            if let Some(first) = first {
                let start = if first > 0 && matches!(session.turns[first - 1], aui_protocol::Turn::User { .. }) { first - 1 } else { first };
                let start = if turns.len() > 1 { 0 } else { start };
                let tail = session.turns[start..].to_vec();
                let muse_stamp = self.session_list.read(cx).index.get(&session_id).and_then(|entry| entry.updated_at_us);
                let (state, provider, id) = (crate::store::support_dir(), provider.clone(), session_id.clone());
                // Deletion and rename wait on the same writer before touching the transcript.
                crate::db::run_ordered(move || crate::transcripts::record_settled(&state, &provider, &id, muse_stamp, start, &tail));
            }
        }
        // A compaction alone: the row re-reads (and repaints) through its
        // own sync; nothing else moves.
        if turns.iter().all(|(turn_id, _)| compactions.contains(turn_id)) {
            self.sync_row_live(&session_id, false, cx);
            return;
        }
        // Count exchanges, as muse rows do: the folded assistant
        // turns, never a blind increment — a reopen replays the
        // same `TurnFinished`s, and incrementing again read "2
        // turns" for one user+assistant exchange.
        let exchanges = runtime
            .read(cx)
            .session()
            .map(|session| {
                session
                    .turns
                    .iter()
                    .filter(|turn| matches!(turn, aui_protocol::Turn::Assistant { .. }))
                    .filter(|turn| !crate::provider_sessions::is_compaction_turn(turn))
                    .count() as u64
            })
            .unwrap_or(0);
        let counted_before = self.session_list.read(cx).provider_sessions.get(&session_id).map(|record| record.turns);
        // Only a turn this window admitted is activity: a reopen's
        // replay may correct the count, never the row's time.
        let live = self.open_state.turns_admitted.contains(&session_id);
        if self.session_list.update(cx, |list, _| {
            crate::provider_sessions::note_settled_turn_counted(&mut list.provider_sessions, &session_id, exchanges, live)
        }) {
            self.persist_provider_sessions(cx);
        }
        self.rejoin_provider_row(&session_id, cx);
        // A replayed settle — a reopen folding history the record
        // already counted — counted nothing. It is not new work, so
        // it starts no model work either (an imported session has
        // no stored byline, and its reopen fired a paid rewrite on
        // its own provider, 2026-10-30).
        let counted = self.session_list.read(cx).provider_sessions.get(&session_id).map(|record| record.turns) != counted_before;
        // A new exchange is new searchable words (docs/50 P3): the
        // sync re-reads this one transcript and skips every other
        // row on its fingerprint. A replayed settle counts nothing
        // and syncs nothing.
        if counted {
            let ids: std::collections::HashSet<String> = std::iter::once(session_id.clone()).collect();
            self.rebuild_search_index_for(&ids, cx);
        }
        self.sync_row_live(&session_id, false, cx);
        // The free excerpt lands only for a turn this window ran.
        // A reopen's replay settles too, and landing there rewrote
        // the row's second line just because it was clicked
        // (owner, 2026-11-12): a session made in the CLI swapped its
        // first prompt for its last reply on open.
        if live {
            // Compare with the previous pair before replacing it with this
            // turn's free excerpt. Any rewrite lands asynchronously.
            if counted {
                self.maybe_rewrite_byline(&runtime, cx);
            }
            self.record_last_summary(&runtime, cx);
            // A turn may have landed and removed its own
            // worktree, or the folder went meanwhile.
            self.check_session_folder(&session_id, cx);
        }
        // A settled pack turn fails its handoff here, with its
        // reason on the card and the row — never a silent Active.
        self.reconcile_pack_turns(cx);
        if counted {
            self.title_from_transcript(&runtime, cx);
        }
        // The lane settled: repaint on this path even if the
        // view's own notify raced the event delivery (W8c).
        cx.notify();
    }

    /// A fresh session's composer chip picked another provider:
    /// nothing was ever sent, so the pick becomes the default and a
    /// new session starts on it — on the provider lane when the pick
    /// is not muse. Y2b: the old view stays active and drawn (composer
    /// locked, chip already on the pick) until the replacement
    /// activates in the same update — no empty-state frame between.
    pub(super) fn on_switch_provider(&mut self, runtime: Entity<SessionRuntime>, provider: &ProviderId, cx: &mut Context<Self>) {
        let (mode, effort) = runtime.read(cx).draft_settings();
        self.replace_unsent_draft(runtime, *provider, (mode, effort, None), None, cx);
    }

    /// Restart an unsent session on `model` instead of switching its thread
    /// ([`provider::ProviderTrait::ModelAtThreadStart`]): the replacement
    /// opens on the same provider with the model at its thread's start, so
    /// its first turn carries no model switch (about
    /// 4.4k tokens in every later Codex request). The session id changes —
    /// the backend mints it on the start — and nothing was keyed by the old
    /// one beyond what any retired draft leaves (`close_view` drops its
    /// zero-turn record with the view).
    fn on_restart_on_model(&mut self, runtime: Entity<SessionRuntime>, model: &str, cx: &mut Context<Self>) {
        let (provider, old) = (runtime.read(cx).provider_kind(), runtime.read(cx).session_id.clone());
        crate::baaz_log!("restart on model provider={} session={old} model={model}", provider.as_str());
        let (mode, effort) = runtime.read(cx).draft_settings();
        self.replace_unsent_draft(runtime, provider, (mode, effort, Some(model.to_owned())), None, cx);
    }

    /// Start the open unsent draft again when the person changed, since it
    /// opened, what a session reads only then: a server added in
    /// Settings › MCP reaches the draft they go back to, with its words,
    /// model, mode and effort. Nothing for any other session.
    pub(crate) fn refresh_stale_draft(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.active.as_ref().map(|view| view.read(cx).runtime().clone()) else { return };
        if !runtime.read(cx).launch_is_stale() || !matches!(self.draft_move_refusal(&runtime, cx), Ok(false)) {
            return;
        }
        let (provider, old) = (runtime.read(cx).provider_kind(), runtime.read(cx).session_id.clone());
        crate::baaz_log!("draft {old}: its MCP servers or skills changed; starting it again");
        let (mode, effort) = runtime.read(cx).draft_settings();
        let model = runtime.read(cx).standing_model();
        self.replace_unsent_draft(runtime, provider, (mode, effort, model), crate::providers::configured_acp_agent_id(&old).map(str::to_owned), cx);
        // The project's name for the draft would hand the old one back.
        self.open_state.forget_draft(&old);
    }

    /// Retire `runtime`'s unsent session and start its replacement on
    /// `provider`, carrying the draft's settings (Y2b): the provider switch,
    /// and the restart on a model.
    fn replace_unsent_draft(
        &mut self,
        runtime: Entity<SessionRuntime>,
        provider: ProviderId,
        carry: baaz_core::lifecycle::SwitchCarry,
        agent: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let old = runtime.read(cx).session_id.clone();
        let provider = &provider;
        // Y2b2: every switch stamps a fresh generation. A second
        // switch while one is pending supersedes the first: its
        // in-flight open is orphaned (it lands stale — child shut
        // down, nothing parked) and the still-queued first task
        // sees the moved epoch and starts nothing.
        if self.open_state.is_replacing() {
            self.open_state.next_open();
        } else {
            // A provider reopen may be pending instead (no
            // replace marked, the old view still active) — invalidate
            // it like any other navigation does, so its late
            // landing never steals this switch's replacement.
            self.cancel_pending_switch(cx);
        }
        // The replacement starts on a task, but the switch is
        // already in flight as far as scripted verbs are concerned:
        // claiming it now keeps a following `send:` waiting for the
        // lane instead of failing on the closed draft — and the
        // claim is what lets the start through the one-session
        // guard (see [`OpenState::begin_switch`]).
        let same_provider = carry.2.is_some() || agent.is_some();
        let epoch = self.open_state.begin_switch(old.clone(), carry);
        // On the same provider the project's draft name would hand the
        // replaced view straight back (`draft_serves` matches its lane):
        // the replacement names itself when it is drawn.
        if same_provider {
            self.open_state.drafts.retain(|_, id| *id != old);
        }
        self.select_new_provider(*provider, cx);
        let agent_name = if *provider == ProviderId::Acp {
            self.providers.acp_catalog().and_then(|catalog| catalog.select(agent.as_deref())).map(|agent| agent.name)
        } else {
            None
        };
        runtime.update(cx, |rt, cx| rt.set_switching_to(Some(*provider), agent_name.as_deref(), cx));
        if let Some(active) = self.active.clone().filter(|v| v.read(cx).rt(cx).session_id == old) {
            let visible = active.read(cx).runtime().clone();
            if visible != runtime {
                visible.update(cx, |rt, cx| rt.set_switching_to(Some(*provider), agent_name.as_deref(), cx));
            }
        }
        self.tasks.push(cx.spawn(async move |this, cx| {
            let _ = this.update_in(cx, |this, window, cx| {
                this.new_session_for_switch(epoch, agent, window, cx)
            });
        }));
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
thread_local! {
    /// How many times [`Harness::settle_turns`] ran on this thread: what
    /// the F14 test counts (a reopen of N turns settles once).
    pub(crate) static SETTLES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `/status`'s first line for a provider without a billing tier: its own
/// sign-in, as its card on Settings › Providers names it.
pub(crate) fn account_line(statuses: &[crate::provider_status::ProviderStatus], provider: ProviderId) -> String {
    use crate::provider_status::Auth;
    let signed_in = statuses.iter().find(|status| status.provider == provider).and_then(|status| match &status.auth {
        Auth::SignedIn { email, plan, .. } => Some((email.clone(), plan.clone())),
        _ => None,
    });
    match signed_in {
        Some((email, plan)) => {
            let who = email.unwrap_or_else(|| "signed in".to_owned());
            match plan.filter(|p| !p.trim().is_empty()) {
                Some(plan) => format!("Account: {who} · {plan}"),
                None => format!("Account: {who}"),
            }
        }
        None => "Account: not signed in".to_owned(),
    }
}
