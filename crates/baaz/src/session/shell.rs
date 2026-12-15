//! The two session-level operations that are neither a turn nor an
//! answer: `session/userShell` and `session/fork`.
//!
//! Part of [`SessionRuntime`]; see [`crate::session`] for what the
//! entity owns and why these are its own files.

use super::*;

impl SessionRuntime {
    // ------------------------------------------------------------ user shell

    /// A draft starting with `!` is a shell command, not a turn (research
    /// §1.12).
    ///
    /// It is also the free way to raise a real approval, and free here means
    /// what it says: a user shell command is run by the **server**, not by the
    /// model, so no provider turn is started and nothing is billed on any
    /// provider. (`echo` itself is not a free provider — see the `main.rs`
    /// header — but this path never reaches one.) Under `promptUnmatched`,
    /// `!echo hi && ls` raises the two-stage approval that
    /// `fixtures/msp/transcript-approve.jsonl` records.
    pub fn run_user_shell(&mut self, command_text: String, cx: &mut Context<Self>) {
        // The provider's own session shell (`RunShell`), gated by the
        // registry mirror: only Muse offers one (`session/userShell`,
        // granted at initialize); Claude Code and Codex declare it
        // `Unavailable`, and their `!` runs in Baaz instead
        // ([`Self::run_local_shell`], docs/90 10.4).
        if !crate::providers::capability_state(self.provider_kind(), provider::Capability::SessionShell)
            .allows_attempt()
        {
            let reason = crate::providers::gate(self.provider_kind(), provider::Capability::SessionShell)
                .unwrap_or_else(|| "Shell commands are not available on this provider.".into());
            self.set_banner(Some(Banner::plain(reason)), cx);
            return;
        }
        if let Some(notice) = self.notices.lease_notice.clone() {
            self.set_banner(Some(Banner::plain(notice)), cx);
            return;
        }
        self.set_banner(None, cx);
        let command_id = provider::new_request_id();
        self.remember_command(&command_id, &format!("!{command_text}"));
        let command = ProviderCommand::RunShell {
            request_id: command_id,
            session_id: self.session_id.clone(),
            command: command_text.clone(),
        };
        let retry = command_text.clone();
        self.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                this.report_provider_retryable(&error, BannerAction::RetryShell(retry), cx);
            }
        });
        cx.emit(RuntimeEvent::Changed);
    }

    /// docs/90 10.4: `!command` where the provider has no session
    /// shell of its own (Claude Code, Codex). Baaz runs the line in the
    /// session's folder through the person's login shell
    /// ([`baaz_core::shell_line::run`], the `posix_spawn` helper, never
    /// `pre_exec`), draws it as the command card Muse's own shell line draws
    /// (`$ <command>`), and keeps the command and its output for the
    /// person's next message ([`Self::take_shell_notes`]). No model turn
    /// starts on its own (D25), so a running turn is left alone: the card
    /// lands after it.
    pub(crate) fn run_local_shell(&mut self, command_text: String, cx: &mut Context<Self>) {
        if let Some(notice) = self.notices.lease_notice.clone() {
            self.set_banner(Some(Banner::plain(notice)), cx);
            return;
        }
        let folder = std::path::PathBuf::from(self.workspace_path());
        if !folder.is_dir() {
            self.set_banner(Some(Banner::plain("This session's folder is not there, so the command has nowhere to run.")), cx);
            return;
        }
        self.set_banner(None, cx);
        let card_id = format!("{LOCAL_SHELL_PREFIX}{}", provider::new_request_id());
        let landed = self.append_client_block(&card_id, local_shell_card(&card_id, &command_text, None, None));
        self.announce_landed(&landed, cx);
        let started = std::time::Instant::now();
        let command = command_text.clone();
        let run = cx.background_spawn(async move {
            let env: Vec<_> = std::env::vars_os().collect();
            let command = baaz_core::shell_line::with_path(&command, provider::env_path::login_path());
            baaz_core::shell_line::run(&shell_program(), &command, &folder, &env, baaz_core::shell_line::TIMEOUT)
        });
        cx.spawn(async move |this, cx| {
            let run = run.await;
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let _ = this.update(cx, |this: &mut Self, cx| this.local_shell_done(&card_id, &command_text, &run, elapsed, cx));
        })
        .detach();
    }

    /// The line finished: its card settles and its note waits for the next
    /// message.
    pub(crate) fn local_shell_done(&mut self, card_id: &str, command: &str, run: &baaz_core::shell_line::ShellRun, elapsed_ms: u64, cx: &mut Context<Self>) {
        let landed = self.replace_client_block(card_id, local_shell_card(card_id, command, Some(run), Some(elapsed_ms)));
        self.announce_landed(&landed, cx);
        self.attachments.shell_notes.push(baaz_core::shell_line::note(command, run));
        cx.emit(RuntimeEvent::Changed);
    }

    /// The shell lines run since the last message, for the one about to
    /// leave (docs/90 10.4): taken, so each goes once.
    pub(crate) fn take_shell_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.attachments.shell_notes)
    }

    /// A message that never left gives its shell lines back, ahead of any
    /// run since.
    pub(crate) fn put_back_shell_notes(&mut self, mut notes: Vec<String>) {
        notes.append(&mut self.attachments.shell_notes);
        self.attachments.shell_notes = notes;
    }

    // ------------------------------------------------------------------ fork

    /// `/fork`, and an assistant turn's "Fork from here".
    ///
    /// The cut point is a **turn id** of a completed turn: naming an in-progress
    /// one is `forkBoundaryInvalid`. Invoked from `/fork` with nothing named, it
    /// is the newest completed turn.
    pub fn fork(&mut self, last_turn_id: Option<String>, cx: &mut Context<Self>) {
        // The provider lane forks through the seam: `ForkSession` where
        // the capability is anything but `Unavailable`, the fork opening
        // as a new provider-lane view on the same provider — and a refusal
        // banners its reason rather than going quiet.
        if !crate::providers::capability_state(self.provider_kind(), provider::Capability::ForkSession)
            .allows_attempt()
        {
            let reason = crate::providers::gate(
                self.provider_kind(),
                provider::Capability::ForkSession,
            )
            .unwrap_or_else(|| "Forking is not available on this provider.".into());
            self.set_banner(Some(Banner::plain(reason)), cx);
            return;
        }
        let through_turn =
            last_turn_id.or_else(|| self.newest_completed_turn());
        // docs/90 10.5: the row menu's Fork and `/fork` take the
        // same road as "Branch from here" — its own worktree in a git
        // folder, recorded and nested under this session — when the turn
        // answers a message the person sent.
        if let Some(through) = through_turn.clone() {
            if let Some(message) = self.message_before(&through) {
                if self.provider_kind().has(provider::ProviderTrait::ForkIntoFolder) {
                    if let Some(folder) = self.folder.checkpoints.folder() {
                        cx.emit(SessionEvent::BranchIntoWorktree {
                            message,
                            through,
                            folder: folder.to_path_buf(),
                            key: self.folder.checkpoints.key().map(str::to_owned),
                            edit: false,
                        });
                        return;
                    }
                }
                self.send_branch(message, through, None, false, cx);
                return;
            }
        }
        let request_id = provider::new_request_id();
        let mut origin = self.fork_origin(&request_id, None, through_turn.as_deref());
        let command = ProviderCommand::ForkSession {
            request_id,
            session_id: self.session_id.clone(),
            through_turn,
            metadata_only: false,
            mode: Some(self.mode()),
            workspace: None,
        };
        let provider = self.provider_kind();
        self.provider_send(command, cx, move |this, result, cx| match result.map(provider::Ack::into_fork) {
            Ok(Some((session_id, prepared))) => {
                origin.prepared = prepared;
                cx.emit(SessionEvent::ForkedOnProvider { session_id, provider, workspace: None, origin });
            }
            Ok(_) => {
                this.set_banner(Some(Banner::plain("The fork answered without a session.")), cx);
            }
            Err(error) if error.hint() == provider::RefusalHint::BadBoundary => {
                this.set_banner(Some(Banner::plain("That turn is still running, so there is nothing to fork from yet.")), cx);
            }
            Err(error) => this.report_provider_error(&error, cx),
        });
    }

    /// The newest user message's turn id (captures).
    #[cfg(feature = "probe")]
    pub(crate) fn last_user_turn_id(&self) -> Option<String> {
        self.session()?.turns.iter().rev().find_map(|t| match t {
            aui_protocol::Turn::User { id, .. } => Some(id.clone()),
            _ => None,
        })
    }

    /// "Branch from here" on the user message `message`: a
    /// fork through that message's answer (the assistant turn after it),
    /// opened as its own session beside this one; the app records the
    /// branch and nests it under this session. A message with no finished
    /// answer yet says so. Returns whether the fork was asked for (a
    /// refusal is the banner).
    ///
    /// docs/87 18.9: in a git folder, on a provider whose fork can move,
    /// the window first cuts a worktree at that turn's checkpoint
    /// ([`SessionEvent::BranchIntoWorktree`]) and the branch runs there;
    /// elsewhere it shares this session's folder ([`Self::send_branch`]).
    pub(crate) fn branch_from(&mut self, message: &str, cx: &mut Context<Self>) -> bool {
        // A fork that copies the whole session is not a branch.
        if !self.provider_kind().has(provider::ProviderTrait::ForkAtTurn) {
            self.set_banner(Some(Banner::plain(format!("{} cannot branch from a message yet.", self.provider_kind().label()))), cx);
            return false;
        }
        let answer = self.session().and_then(|session| {
            let at = session.turns.iter().position(|t| matches!(t, aui_protocol::Turn::User { id, .. } if id == message))?;
            session.turns[at + 1..].iter().find_map(|t| match t {
                aui_protocol::Turn::Assistant { id, .. } => Some(id.clone()),
                _ => None,
            })
        });
        let running = self.turn.running.as_ref().map(|r| r.turn_id.clone());
        let Some(through) = answer.filter(|id| Some(id) != running.as_ref()) else {
            self.set_banner(Some(Banner::plain("This message has no finished answer yet, so there is nothing to branch from.")), cx);
            return false;
        };
        self.branch_through(message, through, false, cx);
        true
    }

    /// A-038: a user message's Edit is "edit and resend from here": a
    /// branch through the answer *before* that message, opened as its own
    /// session with the message's words and attachments back in its
    /// composer, so what is sent next replaces the message there and
    /// nothing is added to this conversation. The transcript offers Edit
    /// only where this can work ([`Self::first_message`]); the refusals here are
    /// banners for a message that changed since it drew.
    pub(crate) fn edit_from(&mut self, message: &str, cx: &mut Context<Self>) -> bool {
        if !self.provider_kind().has(provider::ProviderTrait::ForkAtTurn) {
            self.set_banner(Some(Banner::plain(format!("{} cannot branch from a message yet.", self.provider_kind().label()))), cx);
            return false;
        }
        let Some(session) = self.session() else { return false };
        let running = self.turn.running.as_ref().map(|r| r.turn_id.as_str());
        let Some(through) = edit_point(&session.turns, message, running) else {
            self.set_banner(Some(Banner::plain("There is no finished answer before this message to branch from, so it can't be edited.")), cx);
            return false;
        };
        self.branch_through(message, through, true, cx);
        true
    }

    /// The session's first user message: it has no answer before it, so
    /// the transcript offers it no Edit (A-038).
    pub(crate) fn first_message(&self) -> Option<String> {
        self.session()?.turns.iter().find_map(|turn| match turn {
            aui_protocol::Turn::User { id, .. } => Some(id.clone()),
            _ => None,
        })
    }

    /// The words and attachments of user message `message`, as a draft for
    /// the composer of the branch its Edit opened (A-038): the pictures and
    /// files read back from where the sent turn keeps them — what Baaz kept
    /// of the send (`crate::sent`, paired by `pair_from` as the transcript pairs it for the
    /// turn's tiles) before the provider's echo, which for Codex carries a
    /// picture as a `data:` URL with no path (seen live 10 Dec). A quote
    /// goes back as the words the message carried.
    pub(crate) fn edit_draft(&self, message: &str) -> Option<Draft> {
        let session = self.session()?;
        let (text, echoed) = session.turns.iter().find_map(|turn| match turn {
            aui_protocol::Turn::User { id, text, attachments, .. } if id == message => Some((text.clone(), attachments.clone())),
            _ => None,
        })?;
        let turns: Vec<std::rc::Rc<aui_protocol::Turn>> = session.turns.iter().cloned().map(std::rc::Rc::new).collect();
        let mut paired = std::collections::HashMap::new();
        crate::sent::pair_from(&turns, &self.attachments.sent_items, 0, &mut Vec::new(), &mut paired);
        let kept = paired.remove(message).map(|item| item.attachments).filter(|kept| !kept.is_empty());
        let attachments = kept.unwrap_or(echoed);
        let mut draft = Draft { text, ..Draft::default() };
        for attachment in attachments {
            let Some(path) = attachment.path.as_deref().filter(|_| attachment.quote_of.is_none()) else { continue };
            let path = std::path::Path::new(path);
            let id = provider::new_request_id();
            let read = match attachment.kind {
                aui_protocol::AttachmentKind::Image => crate::images::from_path(id, path).map(|mut image| {
                    image.name = attachment.name.clone();
                    draft.images.push(image);
                }),
                _ if attachment.name == baaz_core::attachments::PASTED_TEXT => std::fs::read_to_string(path)
                    .map(|words| draft.files.push(baaz_core::attachments::pasted_text(id, &words)))
                    .map_err(|error| error.to_string()),
                _ => baaz_core::attachments::from_path(id, path).map(|file| draft.files.push(file)),
            };
            if let Err(error) = read {
                crate::baaz_log!("edit: {} not restored: {error}", attachment.name);
            }
        }
        Some(draft)
    }

    /// Land `deltas` as this session's provider would (the window's tests).
    #[cfg(test)]
    pub(crate) fn land_for_test(&mut self, deltas: Vec<aui_protocol::Delta>, cx: &mut Context<Self>) {
        let session_id = Some(self.session_id.clone());
        self.on_provider_event(provider::ProviderEvent::Deltas { session_id, deltas }, cx);
    }

    /// The composer of a branch an Edit opened takes the edited message's
    /// words and attachments (A-038).
    pub(crate) fn restore_edit(&mut self, draft: Draft, cx: &mut Context<Self>) {
        self.restore_refused_draft(draft, Vec::new(), cx);
    }

    /// Branch at `message` through `through`: its own worktree where the
    /// provider's fork can move and the folder is a git checkout (the
    /// window cuts it first), else in this session's folder. `edit` marks an
    /// Edit's branch, whose composer takes the message back.
    fn branch_through(&mut self, message: &str, through: String, edit: bool, cx: &mut Context<Self>) {
        if self.provider_kind().has(provider::ProviderTrait::ForkIntoFolder) {
            if let Some(folder) = self.folder.checkpoints.folder() {
                cx.emit(SessionEvent::BranchIntoWorktree {
                    message: message.to_owned(),
                    through,
                    folder: folder.to_path_buf(),
                    key: self.folder.checkpoints.key().map(str::to_owned),
                    edit,
                });
                return;
            }
        }
        self.send_branch(message.to_owned(), through, None, edit, cx);
    }

    /// Fork through `through` for the branch at `message`, in `workspace`
    /// (its own worktree) or, with `None`, in this session's folder; the
    /// branch is recorded and opened as its own session. `edit`: an Edit's
    /// branch, whose composer takes the message back (A-038).
    pub(crate) fn send_branch(&mut self, message: String, through: String, workspace: Option<String>, edit: bool, cx: &mut Context<Self>) {
        let request_id = provider::new_request_id();
        let mut origin = self.fork_origin(&request_id, Some(message.clone()), Some(&through));
        origin.edit = edit;
        let command = ProviderCommand::ForkSession {
            request_id,
            session_id: self.session_id.clone(),
            through_turn: Some(through),
            metadata_only: false,
            mode: Some(self.mode()),
            workspace: workspace.clone(),
        };
        let provider = self.provider_kind();
        self.provider_send(command, cx, move |this, result, cx| match result.map(provider::Ack::into_fork) {
            // docs/90 10.5: the branch is recorded (`Branched`) once it
            // opens, under the id it opens as — a Codex branch's real id
            // comes from its own app-server, not this ack.
            Ok(Some((session_id, prepared))) => {
                origin.prepared = prepared;
                *this.folder.branch_counts.entry(message.clone()).or_insert(0) += 1;
                cx.emit(SessionEvent::ForkedOnProvider { session_id, provider, workspace: workspace.clone(), origin: origin.clone() });
                cx.emit(RuntimeEvent::Changed);
            }
            Ok(_) => this.set_banner(Some(Banner::plain("The branch answered without a session.")), cx),
            Err(error) => this.report_provider_error(&error, cx),
        });
    }

    /// The completed assistant turns, newest first: the rows of the `/fork`
    /// picker. Each row is the turn id, the first line of the user prompt that
    /// started the turn, and the turn's wall-clock time.
    ///
    /// The filter is the same one a fork may name: no running turn (naming an
    /// in-progress one is `forkBoundaryInvalid`), no client-authored marker or
    /// plan turn. A `Turn::User`'s id is the message item's, not a turn id, so
    /// user turns only lend their text to the row that follows them.
    pub fn fork_turns(&self) -> Vec<(String, String, String)> {
        let Some(session) = self.session() else { return Vec::new() };
        let running = self.turn.running.as_ref().map(|r| r.turn_id.as_str());
        // docs/90 10.5: a provider that resumes nothing before the
        // session's last compaction cannot branch from a turn before it; the
        // row says so, and the adapter refuses the pick with the reason.
        let compacted_after = |at: usize| {
            session.turns[at + 1..].iter().any(|turn| {
                turn.blocks().iter().any(|block| matches!(block, aui_protocol::Block::Marker { kind: aui_protocol::MarkerKind::ContextCompacted, .. }))
            })
        };
        let after_compaction_only = self.provider_kind().has(provider::ProviderTrait::ForkAfterLastCompaction);
        let mut prompt = String::new();
        let mut rows: Vec<(String, String, String)> = Vec::new();
        // docs/90 10.5 (P2-10): one row per message the person sent —
        // the last finished turn answering it — so a message answered in two
        // turns (Muse's reminder tail) is listed once.
        let mut answered = false;
        for (at, turn) in session.turns.iter().enumerate() {
            match turn {
                aui_protocol::Turn::User { text, .. } => {
                    prompt = text.clone();
                    answered = false;
                }
                aui_protocol::Turn::Assistant { id, blocks, meta, .. } => {
                    if Some(id.as_str()) == running {
                        continue;
                    }
                    // The client authors turns of its own — marker rows, plan
                    // cards, `!` shell lines — and none is a turn the server
                    // could fork at.
                    if id.starts_with("marker:") || id.starts_with("plan-") || id.starts_with(LOCAL_SHELL_PREFIX) {
                        continue;
                    }
                    let detail = if after_compaction_only && compacted_after(at) {
                        "Before the last compaction, cannot branch here".to_owned()
                    } else {
                        fork_time(meta)
                    };
                    let row = (id.clone(), fork_label(&prompt, blocks), detail);
                    match rows.last_mut() {
                        Some(last) if answered => *last = row,
                        _ => rows.push(row),
                    }
                    answered = !prompt.is_empty();
                }
            }
        }
        rows.reverse();
        rows
    }

    /// docs/90 10.5: the person's message a turn answers — the nearest user
    /// turn before it.
    fn message_before(&self, turn_id: &str) -> Option<String> {
        let turns = &self.session()?.turns;
        let at = turns.iter().position(|turn| turn.id() == turn_id)?;
        turns[..at].iter().rev().find_map(|turn| match turn {
            aui_protocol::Turn::User { id, .. } => Some(id.clone()),
            _ => None,
        })
    }

    /// docs/90 10.5: what a fork through `through` carries to the window.
    fn fork_origin(&self, request_id: &str, message: Option<String>, through: Option<&str>) -> crate::session::ForkOrigin {
        let turn_label = through
            .and_then(|through| self.fork_turns().into_iter().find(|(id, _, _)| id == through))
            .map(|(_, label, _)| label)
            .unwrap_or_default();
        let provider = self.provider_kind();
        let model = Some(self.model_id())
            .filter(|model| !model.is_empty() && *model != self.provider_id && !crate::app::sessions::names_the_default(provider, model));
        crate::session::ForkOrigin { prepared: None, source: self.session_id.clone(), request_id: request_id.to_owned(), message, turn_label, model, effort: self.picks.effort, edit: false }
    }

    /// docs/90 10.8: a branch that just opened stands on its
    /// source's model and effort, whatever its CLI resumed the fork on. The
    /// effort holds against the adapter's report of the fork's own level
    /// until the branch's first turn ([`Self::hold_effort`]).
    pub(crate) fn carry_branch_picks(&mut self, origin: &crate::session::ForkOrigin, cx: &mut Context<Self>) {
        self.hold_effort(origin.effort, cx);
        if let Some(model) = origin.model.as_ref().filter(|model| **model != self.model_id()) {
            self.set_model(model, cx);
        }
    }

    /// The branch's first row, as [`Self::show_branch_origin`] put it up.
    #[cfg(test)]
    pub(crate) fn branch_origin_row(&self) -> Option<aui_protocol::Block> {
        self.handoff.handoff_divider().and_then(|turn| turn.blocks().first().cloned())
    }

    /// docs/90 10.5: the branch's first row — "Branched from <source> at
    /// `<turn>`", linking back — drawn above its history as the view-side
    /// divider a hand-off uses (the `ForkedFrom` marker; the transcript
    /// joins in the source's title). A hand-off's divider is left alone.
    ///
    /// The bubbles of the history it was cut from come along too:
    /// without them a message read as the agent got it, files and Baaz's
    /// notices included; and what each was sent with, so a comment keeps
    /// the lines it was about.
    pub(crate) fn show_branch_origin(&mut self, origin: &crate::session::ForkOrigin, cx: &mut Context<Self>) {
        let (provider, source, branch) = (self.provider_id.clone(), origin.source.clone(), self.session_id.clone());
        crate::db::run(crate::db::path(), move |db| {
            if let Err(why) = baaz_core::db::turns::copy_displays(&db.conn, &provider, &source, &branch) {
                crate::baaz_log!("branch: the source's bubble texts were not copied ({why})");
            }
            if let Err(why) = baaz_core::db::attachments::copy_to_branch(&mut db.conn, &provider, &source, &branch) {
                crate::baaz_log!("branch: what the source was sent with was not copied ({why})");
            }
        });
        // Read after the copies above: the writer runs them first.
        self.load_stored(cx);
        if self.handoff.handoff_divider().is_some() {
            return;
        }
        let text = if origin.turn_label.is_empty() {
            format!("Forked from {}", origin.source)
        } else {
            format!("Forked from {} at {}", origin.source, origin.turn_label)
        };
        self.handoff.set_branch_divider(aui_protocol::Turn::Assistant {
            id: BRANCH_ORIGIN_ID.to_owned(),
            blocks: vec![aui_protocol::Block::Marker { kind: aui_protocol::MarkerKind::ForkedFrom, text }],
            meta: aui_protocol::TurnMeta::default(),
            timestamp: None,
        });
        cx.emit(RuntimeEvent::EntriesAppended);
    }

    /// The nth newest completed turn, 1-based: what `/fork <n>` names.
    pub(super) fn nth_completed_turn(&self, n: usize) -> Option<String> {
        self.fork_turns().into_iter().nth(n.saturating_sub(1)).map(|(id, _, _)| id)
    }

    /// The newest turn the server has finished, which is the only boundary a
    /// fork may name.
    pub(super) fn newest_completed_turn(&self) -> Option<String> {
        self.nth_completed_turn(1)
    }

    /// `/fork <n>`: fork the nth newest completed turn with no picker. A
    /// number with no turn behind it is a banner, never a fork of whatever the
    /// server thinks is newest.
    pub(super) fn fork_nth(&mut self, n: usize, cx: &mut Context<Self>) {
        match self.nth_completed_turn(n) {
            Some(last_turn_id) => self.fork(Some(last_turn_id), cx),
            None => {
                self.set_banner(Some(Banner::plain(format!("There is no completed turn #{n} to fork from yet."))), cx);
            }
        }
    }
}

/// The shell a `!` line runs through: the person's login shell; in tests
/// `/bin/sh`, which reads no one's dotfiles.
fn shell_program() -> std::ffi::OsString {
    #[cfg(test)]
    return std::ffi::OsString::from("/bin/sh");
    #[cfg(not(test))]
    baaz_core::shell_line::login_shell()
}

/// The id of a branch's first row (docs/90 10.5).
pub(crate) const BRANCH_ORIGIN_ID: &str = "marker:branched-from";

/// The id prefix of a shell line Baaz ran itself (docs/90 10.4).
pub(crate) const LOCAL_SHELL_PREFIX: &str = "baaz-shell-";

/// The command card for a shell line Baaz runs: running (`run` `None`), or
/// settled with its output. The same face Muse's own shell line folds to.
fn local_shell_card(id: &str, command: &str, run: Option<&baaz_core::shell_line::ShellRun>, elapsed_ms: Option<u64>) -> aui_protocol::Block {
    use aui_protocol::{ToolBody, ToolKind, ToolStatus};
    let status = match run {
        None => ToolStatus::Running,
        Some(run) if run.exit_code == Some(0) => ToolStatus::Success,
        Some(_) => ToolStatus::Error,
    };
    aui_protocol::Block::ToolCall {
        id: id.to_owned(),
        kind: ToolKind::Shell,
        verb: "$".to_owned(),
        target: command.to_owned(),
        status,
        duration_ms: elapsed_ms,
        body: ToolBody::Shell {
            output_lines: run.map(baaz_core::shell_line::ShellRun::card_lines).unwrap_or_default(),
            exit_code: run.and_then(|run| run.exit_code),
            live: run.is_none(),
        },
        diff_stat: None,
    }
}

/// Where an Edit of user message `message` branches (A-038): the provider
/// turn of the last finished answer before it. A lane's steer part
/// (`<turn>~steer-<n>`) forks as its turn. `None` when there is no answer
/// before the message, that answer still runs, or the message was steered
/// into that turn (the turn holds it, so no fork stops before it).
fn edit_point(turns: &[aui_protocol::Turn], message: &str, running: Option<&str>) -> Option<String> {
    let at = turns.iter().position(|turn| matches!(turn, aui_protocol::Turn::User { id, .. } if id == message))?;
    let answer = turns[..at].iter().rev().find_map(|turn| match turn {
        aui_protocol::Turn::Assistant { id, .. }
            if !id.starts_with("marker:") && !id.starts_with("plan-") && !id.starts_with(LOCAL_SHELL_PREFIX) =>
        {
            Some(id.split(super::lane::STEER_PART_MARK).next().unwrap_or(id).to_owned())
        }
        _ => None,
    })?;
    let steered = turns.get(at + 1).is_some_and(|next| {
        next.id().strip_prefix(answer.as_str()).is_some_and(|rest| rest.starts_with(super::lane::STEER_PART_MARK))
    });
    (Some(answer.as_str()) != running && !steered).then_some(answer)
}

impl super::runtime_parts::FolderState {
    /// Whether this session's branches share its folder (docs/87 18.9).
    pub(crate) fn branches_share_folder(&self) -> bool {
        self.branches_share_folder
    }

    /// `branches-fixture:nongit`: a capture's folder reads as outside git.
    #[cfg(feature = "probe")]
    pub(crate) fn set_branches_share_folder_for_capture(&mut self) {
        self.branches_share_folder = true;
    }
}
