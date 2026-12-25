//! Words between sessions: sends, the wake rules, background opens, watches and waits.
use super::*;

/// Say `message` to the session behind `runtime` as soon as it can hear it;
/// how, in words. A steer needs a turn the server has accepted; one still
/// being submitted (or a provider that does not steer) queues behind, where
/// the provider queues: an ACP agent takes one prompt at a time and hears
/// nothing until its turn ends.
pub(super) fn steer_or_send(runtime: &gpui::Entity<crate::session::SessionRuntime>, message: String, cx: &mut Context<Harness>) -> &'static str {
    let (running, busy, steers) = {
        let rt = runtime.read(cx);
        (rt.turn.turn_running(), rt.turn.busy(), baaz_core::providers::capability_state(rt.provider_kind(), provider::Capability::SteerTurn).allows_attempt())
    };
    let steer = running && steers;
    runtime.update(cx, |rt, cx| if steer { rt.steer_text(message, cx) } else { rt.send_or_queue(message, cx) });
    match (steer, busy) {
        (true, _) => "steered into its running turn",
        (false, true) => "queued for the end of its turn",
        (false, false) => "sent; it starts a turn",
    }
}

/// What `task_send` revises: the amendment, and the budget as asked (tokens
/// and minutes; what is left out stays as it is).
type Revision = (core::Amendment, Option<(Option<u64>, Option<u64>)>);

impl Harness {
    /// `session_send`: [`Self::deliver_from`], after opening the receiver in
    /// the background when it is in the sidebar but has not been opened
    /// since Baaz started: what the person's own send
    /// to it would do. Nothing on screen changes.
    ///
    /// docs/90 12.3: at most [`MESSAGES_AN_HOUR`] from one session to
    /// another, so two agents answering each other stop; and one the caller
    /// may not wake by itself ([`Self::why_ask_to_wake`]) waits on the
    /// person's card in the caller's session.
    pub(super) fn session_send_call(&mut self, call: PaneCall, to: String, words: String, cx: &mut Context<Self>) {
        if call.session == to {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "that is this session"))));
        }
        let list = self.session_list.read(cx);
        let listed = list.sessions.iter().any(|row| row.id == to) || list.provider_sessions.contains_key(&to);
        let open = self.registry.find_runtime(self.active.as_ref(), &to, cx).is_some();
        if !open && (!listed || list.kept_out(&to)) {
            return call.answer(Err(refuse(Refusal::new(Code::NotFound, format!("session {to} is not in Baaz's sidebar (session_list says which are)")))));
        }
        if let Err(full) = self.room_to_wake(&call.session, &to) {
            return call.answer(Err(full));
        }
        let Some(WakeAsk { mode, away, why }) = self.why_ask_to_wake(&call.session, &call.root, &to, cx) else {
            return self.send_between(call, to, words, cx);
        };
        let Some(caller) = self.registry.find_runtime(self.active.as_ref(), &call.session, cx) else {
            return call.answer(Err(refuse(Refusal::new(Code::NotFound, "your session is not open in Baaz"))));
        };
        let title = self.shown_title(&to, cx);
        let (tx, rx) = futures::channel::oneshot::channel();
        let reply: crate::terminal::service::AskReply = Box::new(move |answer| drop(tx.send(answer)));
        let allows = crate::session::own_ask::Allowed::Message { to: to.clone(), mode, away };
        caller.update(cx, |rt, cx| rt.ask_message(allows, &title, why, &words, reply, cx));
        cx.spawn(async move |this, cx| {
            match rx.await.unwrap_or_else(|_| Err("your session closed before the person answered: nothing was sent".to_owned())) {
                Err(why) => call.answer(Err(refuse(Refusal::new(Code::MorePermitted, why)))),
                Ok(()) => drop(this.update(cx, |this, cx| this.send_between(call, to, words, cx))),
            }
        })
        .detach();
    }

    /// Deliver a `session_send`, opening the receiver first where it is not
    /// open, and count it.
    pub(super) fn send_between(&mut self, call: PaneCall, to: String, words: String, cx: &mut Context<Self>) {
        let deliver = move |this: &mut Self, opened: Result<String, String>, cx: &mut Context<Self>| {
            let outcome = match opened {
                // Others may have come while it opened, or the card waited.
                Ok(id) => this.room_to_wake(&call.session, &id).and_then(|()| this.deliver_from(&call.session, &id, &words, cx)).inspect(|_| {
                    this.registry.orchestra.wakes.note((call.session.clone(), id.clone()), now());
                }),
                Err(why) => Err(refuse(Refusal::new(Code::WrongState, format!("that session could not be opened, so nothing was delivered: {why}")))),
            };
            call.answer(outcome);
        };
        if self.registry.find_runtime(self.active.as_ref(), &to, cx).is_some() {
            return deliver(self, Ok(to), cx);
        }
        self.open_in_background(&to, deliver, cx);
    }

    /// docs/90 12.3: whether `from`'s agent may still wake `to` this hour.
    pub(super) fn room_to_wake(&self, from: &str, to: &str) -> Result<(), String> {
        self.registry.orchestra.wakes.room(&(from.to_owned(), to.to_owned()), MESSAGES_AN_HOUR, now()).map_err(|minutes| {
            refuse(Refusal::new(
                Code::WrongState,
                format!("that session has been woken from yours {MESSAGES_AN_HOUR} times in the last hour, the most one agent may wake another: end your turn and tell the person where this stands (there is room again in {minutes} min)"),
            ))
        })
    }

    /// docs/90 12.3: why the person decides before `from`'s agent wakes
    /// `to`: it may do more than `from` may, or it is another project's. `None` when neither, and for a sender in
    /// Full access, which asks nothing anywhere.
    pub(super) fn why_ask_to_wake(&self, from: &str, root: &std::path::Path, to: &str, cx: &gpui::App) -> Option<WakeAsk> {
        let list = self.session_list.read(cx);
        let own_mode = self.caller_facts(from, cx).map_or(aui_protocol::PermissionMode::DenyUnmatched, |caller| caller.mode);
        if own_mode == aui_protocol::PermissionMode::AllowAll {
            return None;
        }
        let meta_project = |id: &str| list.overrides.get(id).and_then(|meta| meta.project.clone());
        let record = list.provider_sessions.get(to);
        let (folder, mode) = match self.registry.find_runtime(self.active.as_ref(), to, cx) {
            Some(runtime) => {
                let rt = runtime.read(cx);
                (Some(rt.workspace_path().to_owned()), rt.mode())
            }
            // The mode a background open would give it.
            None => {
                let folder = record.and_then(|record| record.workspace.clone());
                let provider = record.and_then(|record| ProviderId::parse_known(&record.provider));
                let mode = provider.map(|provider| self.kept_mode(to, provider, folder.as_deref(), meta_project(to).as_deref(), cx));
                (folder, mode.unwrap_or(aui_protocol::PermissionMode::AllowAll))
            }
        };
        let project = |id: &str, folder: Option<&str>| {
            let row = list.sessions.iter().find(|row| row.id == id).and_then(|row| row.project.clone());
            row.or_else(|| {
                // A worktree is its project's.
                let home = folder.filter(|folder| Self::in_worktree(folder)).and_then(|folder| baaz_core::worktrees::by_path(&crate::store::support_dir(), std::path::Path::new(folder)));
                let home = home.map(|worktree| worktree.project_root.to_string_lossy().into_owned());
                list.projects.resolve(home.as_deref().or(folder), meta_project(id).as_deref()).map(|project| project.id.clone())
            })
        };
        let root = root.to_string_lossy();
        let (ours, theirs) = (project(from, Some(&root)), project(to, folder.as_deref()));
        let same = if ours.is_none() && theirs.is_none() { folder.as_deref() == Some(&*root) } else { ours == theirs };
        let why = match (core::permission_rank(mode) > core::permission_rank(own_mode), same) {
            (true, _) => format!("That session is in {}, this one in {}: it can do things this one would have to ask you about.", mode_word(mode), mode_word(own_mode)),
            (false, false) => "That session is in another project: the message starts work there.".to_owned(),
            (false, true) => return None,
        };
        Some(WakeAsk { mode, away: !same, why })
    }

    /// Open a listed session without showing it; `then` hears its live id.
    /// Refused for one the person's own click is opening right now.
    pub(super) fn open_in_background(&mut self, session: &str, then: impl FnOnce(&mut Self, Result<String, String>, &mut Context<Self>) + 'static, cx: &mut Context<Self>) {
        if let Some(waiting) = self.registry.orchestra.opening.get_mut(session) {
            waiting.push(Box::new(then));
            return;
        }
        if self.pending_switch_dest(cx).as_deref() == Some(session) {
            return then(self, Err("it is opening on screen right now; send again in a moment".to_owned()), cx);
        }
        self.adopt_listed_record(session, cx);
        let record = self.session_list.read(cx).provider_sessions.get(session).cloned();
        let Some((record, provider)) = record.and_then(|record| ProviderId::parse_known(&record.provider).map(|id| (record, id))) else {
            return then(self, Err(format!("Baaz has no record of session {session}")), cx);
        };
        let project = self.session_list.read(cx).overrides.get(session).and_then(|meta| meta.project.clone());
        let mode = self.kept_mode(session, provider, record.workspace.as_deref(), project.as_deref(), cx);
        crate::baaz_log!("orchestra: {session} is not open; opening it in the background for a message");
        self.registry.orchestra.opening.insert(session.to_owned(), vec![Box::new(then)]);
        let session = session.to_owned();
        self.run_on_main(cx, move |this, window, cx| {
            let wanted = session.clone();
            this.reopen_worker(&wanted, mode, move |this, opened, cx| {
                // A provider that pages its history (Muse) resumes without
                // it: it pages in now, for the person's next look.
                if let Ok(id) = &opened {
                    if provider.has(provider::ProviderTrait::PagesHistory) {
                        if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), id, cx) {
                            runtime.update(cx, |rt, cx| rt.backfill_lane(cx));
                        }
                    }
                }
                for then in this.registry.orchestra.opening.remove(&session).unwrap_or_default() {
                    then(this, opened.clone(), cx);
                }
            }, window, cx);
        });
    }

    /// The person selected a session a message is opening right now: it is
    /// shown when that open lands, never opened a second time. Whether one
    /// was.
    pub(crate) fn show_when_opened(&mut self, session: &str, quiet: bool) -> bool {
        let Some(waiting) = self.registry.orchestra.opening.get_mut(session) else { return false };
        waiting.push(Box::new(move |this, opened, cx| {
            if let Ok(id) = opened {
                this.run_on_main(cx, move |this, window, cx| if quiet { this.resume_quiet(id, window, cx) } else { this.resume(id, window, cx) });
            }
        }));
        true
    }

    /// Deliver `words` from the session `from` to the session `to`, marked
    /// as an agent's (it carries no approval): steered into a running turn
    /// where the provider steers, queued behind it where it doesn't, a new
    /// turn on an idle session. Only a session open in Baaz. To one of
    /// `from`'s own task workers it reads as from its lead, a revision of
    /// its task; to anyone else as another session's.
    pub(crate) fn deliver_from(&mut self, from: &str, to: &str, words: &str, cx: &mut Context<Self>) -> Result<Value, String> {
        if from == to {
            return Err(refuse(Refusal::new(Code::BadArgument, "that is this session")));
        }
        let runtime = self
            .registry
            .find_runtime(self.active.as_ref(), to, cx)
            .ok_or_else(|| refuse(Refusal::new(Code::NotFound, format!("session {to} is not open in Baaz"))))?;
        let list = self.session_list.read(cx);
        let own_worker = self.registry.orchestra.workers.contains_key(to) && list.worker_leads.get(to).map(String::as_str) == Some(from);
        let title = list.sessions.iter().find(|row| row.id == from).map(|row| row.label.clone()).unwrap_or_else(|| "another session".into());
        let message = if own_worker {
            baaz_core::origin::from_lead(from, words)
        } else {
            baaz_core::origin::from_session(&title, from, words)
        };
        // docs/90 6.2: the loop guard — an identical repeat, or a 51st
        // message waiting, is refused rather than sent.
        self.registry.orchestra.inbox.admit(from, to, words).map_err(refuse)?;
        // The receiving row's mark, unless the person is reading it now:
        // the transcript draws 5.4's row there either way.
        if !own_worker && !self.reading_at_end(to, cx) {
            let mark = format!("{}{title} · {}", crate::sidebar::MESSAGE_MARK, baaz_core::origin::first_line(words));
            self.session_list.update(cx, |list, cx| list.set_message_mark(to, Some(mark), cx));
        }
        let how = steer_or_send(&runtime, message, cx);
        Ok(json!({"delivered": how, "session": to}))
    }

    /// docs/90 6.2: `session` finished a turn — the messages that waited on
    /// it have been read, so the throttle lets the same words through again
    /// — and whoever watched it is told (6.3). Every provider's lane comes
    /// through here (`ProviderTurnFinished`).
    pub(crate) fn session_turn_settled(&mut self, session: &str, cx: &mut Context<Self>) {
        self.registry.orchestra.inbox.settled(session);
        self.notify_watchers(session, "finished", cx);
        // Once this turn's own state has settled.
        let (this, session) = (cx.weak_entity(), session.to_owned());
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, cx| this.lead_turn_ended(&session, cx));
        });
    }

    /// docs/90 6.3: `session_watch` with `notify` — `caller` is told once
    /// when each of `sessions` next finishes a turn or is closed, and is
    /// woken by it, on any provider; nothing is sent to the watched session.
    /// Its row says who asked. Refused for the caller itself and for a
    /// session Baaz has not opened (nothing there can finish).
    pub(super) fn watch_for_notice(&mut self, caller: &str, sessions: &[String], cx: &mut Context<Self>) -> Result<Value, String> {
        let mut rows = Vec::new();
        for session in sessions {
            if session == caller {
                return Err(refuse(Refusal::new(Code::BadArgument, "a session cannot watch itself")));
            }
            let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), session, cx) else {
                return Err(refuse(Refusal::new(Code::NotFound, format!("session {session} is not open in Baaz, so it cannot finish a turn (session_list says which are open)"))));
            };
            // docs/90 12.3: a notice wakes the watcher, so two sessions
            // watching each other stop too.
            self.room_to_wake(session, caller)?;
            let working = runtime.read(cx).working();
            rows.push((session.clone(), self.shown_title(session, cx), working));
        }
        let at = now();
        let asker = self.shown_title(caller, cx);
        for (session, _, _) in &rows {
            self.registry.orchestra.watches.add(session, caller, at);
            let mark = format!("{asker} asked to be told when this finishes");
            self.session_list.update(cx, |list, cx| list.set_message_mark(session, Some(mark), cx));
        }
        crate::baaz_log!("orchestra: {caller} watches {} for a notice", sessions.join(", "));
        let watching: Vec<Value> = rows
            .iter()
            .map(|(session, title, working)| json!({"session": session, "title": title, "state": if *working { "working" } else { "idle: you are told when its next turn ends" }}))
            .collect();
        Ok(json!({"watching": watching, "notify": "one message each, when it next finishes a turn or is closed; it wakes you. End your turn now; do not poll. Expires in 12 hours."}))
    }

    /// The name the person sees for `session`.
    pub(super) fn shown_title(&self, session: &str, cx: &gpui::App) -> String {
        self.session_list.read(cx).sessions.iter().find(|row| row.id == session).map(|row| row.label.clone()).unwrap_or_else(|| "another session".into())
    }

    /// docs/90 6.3: tell `session`'s watchers it `ended` ("finished",
    /// "was closed"), each once, as Baaz's own message that wakes them.
    pub(super) fn notify_watchers(&mut self, session: &str, ended: &str, cx: &mut Context<Self>) {
        let watchers = self.registry.orchestra.watches.take(session, now());
        if watchers.is_empty() {
            return;
        }
        let title = self.shown_title(session, cx);
        let line = self
            .registry
            .find_runtime(self.active.as_ref(), session, cx)
            .and_then(|rt| rt.read(cx).last_assistant_text())
            .and_then(|text| crate::byline::excerpt_line(&text))
            .filter(|line| !line.trim().is_empty());
        let time = baaz_core::clock::now_local().format("%H:%M").to_string();
        let mut notice = format!("{title} {ended} · {time}");
        if let Some(line) = line {
            notice.push_str(&format!(" · {line}"));
        }
        notice.push_str(&format!(" (session {session}; session_read reads it)"));
        for watcher in watchers {
            match self.registry.find_runtime(self.active.as_ref(), &watcher, cx) {
                Some(runtime) => {
                    self.registry.orchestra.wakes.note((session.to_owned(), watcher.clone()), now());
                    runtime.update(cx, |rt, cx| rt.send_or_queue(baaz_core::origin::from_baaz(&notice), cx))
                }
                None => crate::baaz_log!("orchestra: {watcher} is not open; {title} {ended} unsaid"),
            }
        }
    }

    /// docs/90 6.2: `sessions` left the list (archive, delete, hide): their
    /// message marks and their waiting messages go with them; whoever
    /// watched them is told they were closed, and their own watches go
    /// (6.3).
    pub(crate) fn forget_session_messages(&mut self, sessions: &[String], delete: bool, cx: &mut Context<Self>) {
        for session in sessions {
            self.notify_watchers(session, "was closed", cx);
            self.stop_served(session, &[], cx);
        }
        if delete {
            for id in sessions {
                self.registry.orchestra.workers.remove(id);
                self.registry.orchestra.agent_opened.remove(id);
                self.registry.orchestra.ending.remove(id);
                self.registry.orchestra.worker_offers.remove(id);
                self.registry.orchestra.waking.remove(id);
                self.registry.orchestra.told.remove(id);
            }
        }
        self.registry.orchestra.watches.forget_watchers(sessions);
        self.registry.orchestra.inbox.forget(sessions);
        self.registry.orchestra.opens.forget(|opener| sessions.contains(opener));
        self.registry.orchestra.wakes.forget(|(from, to)| sessions.contains(from) || sessions.contains(to));
        self.session_list.update(cx, |list, cx| {
            for session in sessions {
                list.set_message_mark(session, None, cx);
            }
        });
    }

    /// Bring `task`'s worker to where it hears: opened in the background
    /// when it is not (Baaz restarted, or it was let go), and known as this
    /// task's, so its budget and its quiet minutes are watched.
    pub(crate) fn reach_worker(&mut self, task: &Task, then: impl FnOnce(&mut Self, Result<String, String>, &mut Context<Self>) + 'static, cx: &mut Context<Self>) {
        let Some(worker) = task.worker_session.clone() else {
            return then(self, Err("the task has no worker".to_owned()), cx);
        };
        let (id, lead) = (task.id.clone(), task.lead_session.clone());
        let known = move |this: &mut Self, opened: Result<String, String>, cx: &mut Context<Self>| {
            if let Ok(session) = &opened {
                this.registry.orchestra.workers.insert(session.clone(), id);
                this.session_list.update(cx, |list, cx| list.set_worker_lead(session, &lead, cx));
                this.terminal_service.page_tools.set_worker_lead(session, Some(&lead));
            }
            then(this, opened, cx);
        };
        if self.registry.find_runtime(self.active.as_ref(), &worker, cx).is_some() {
            return known(self, Ok(worker), cx);
        }
        self.open_in_background(&worker, known, cx);
    }

    /// `task_send`: a message to one of the caller's tasks' worker, from
    /// its lead. With `amend` the lead revises the task first (docs/90 5.3,
    /// D19): the row's criteria (and scope) change, so the worker and
    /// Baaz's check agree, and the worker is told the revised list.
    pub(super) fn task_send_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        // docs/90 6.7: the text inline, or a long one from brief_file.
        let words = match words_or_brief_file(&call.params, "text", &call.root) {
            Ok(words) => words,
            Err(refusal) => return call.answer(Err(refuse(refusal))),
        };
        let amends = call.params.get("amend").is_some_and(|a| !a.is_null());
        let silent = words.is_none();
        // A revision may speak for itself.
        let (Some(id), Some(words)) = (text(&call.params, "task"), words.or_else(|| amends.then(|| "Your task is revised.".to_owned()))) else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the task and the text (or brief_file), or what to amend"))));
        };
        let amendment = match call.params.get("amend") {
            None | Some(Value::Null) => None,
            Some(amend) => {
                let criteria = match amend.get("criteria").map(|_| criteria_of(amend, "criteria")).transpose() {
                    Ok(criteria) => criteria,
                    Err(refusal) => return call.answer(Err(refuse(refusal))),
                };
                // No list is no scope, not "any file".
                if amend.get("scope").is_some_and(|scope| !scope.is_array()) {
                    return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "amend.scope is a list of paths, the whole list ([] is any file)"))));
                }
                let amendment = core::Amendment {
                    criteria,
                    scope: amend.get("scope").map(|_| texts(amend, "scope")),
                    budget: None,
                };
                // What it leaves out of a budget stays as it is, whoever
                // gave it.
                let budget = amend.get("budget").map(|b| (b.get("tokens").and_then(Value::as_u64), b.get("minutes").and_then(Value::as_u64))).filter(|budget| *budget != (None, None));
                if amendment.is_empty() && budget.is_none() {
                    return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "amend takes criteria, scope or budget (tokens, minutes or both)"))));
                }
                Some((amendment, budget))
            }
        };
        // Plan 101 F9: a new scope may be all the work needs.
        if let Some((core::Amendment { criteria, scope: Some(scope), .. }, None)) = &amendment {
            let (scope, criteria) = (scope.clone(), criteria.clone());
            return self.widen_scope(call, id, scope, criteria, silent, amendment, words, cx);
        }
        self.revise_or_say(call, id, amendment, words, cx);
    }

    /// `task_send` with a new scope. Work that failed only on its scope is
    /// judged again on the new one with nothing run, and when that settles it
    /// its worker is told nothing, whatever the message said. Work still
    /// outside it, with something said, any other task, and one whose
    /// `criteria` change too are revised as usual.
    #[allow(clippy::too_many_arguments)]
    fn widen_scope(&mut self, call: PaneCall, id: String, scope: Vec<String>, criteria: Option<Vec<core::Criterion>>, silent: bool, amendment: Option<Revision>, words: String, cx: &mut Context<Self>) {
        let lead = call.session.clone();
        cx.spawn(async move |this, cx| {
            let key = id.clone();
            let judged = cx
                .background_spawn(async move {
                    let load = move |id: String| with_db(move |conn| crate::db::tasks::load(conn, &id).ok().flatten()).flatten();
                    let same = |task: &Task| criteria.as_ref().is_none_or(|new| *new == task.criteria);
                    let found = load(key).filter(|t| t.lead_session == lead && !t.out_of_scope().is_empty() && same(t))?;
                    let judged_at = found.judged().and_then(|v| v["tip"].as_str()).map(str::to_owned);
                    if judged_at.is_some() && judged_at != worker_work::tip_of(&found) {
                        return silent.then(|| Err(Refusal::new(Code::WrongState, format!("task {}'s branch has moved since it was judged: ask its worker to report again", found.id))));
                    }
                    let mut task = found.clone();
                    let still = match task.rejudge_scope(scope, now()) {
                        Ok(still) => still,
                        Err(refusal) => return Some(Err(refusal)),
                    };
                    if !still.is_empty() && !silent {
                        return None;
                    }
                    // The answer to the lead's own call says how it stands.
                    task.lead_told = Some(task.updated_at);
                    with_db(move |conn| {
                        // Stopped, merged or given more while git was read.
                        let row = crate::db::tasks::load(conn, &task.id).ok().flatten();
                        if row.as_ref() != Some(&found) {
                            return Err(Refusal::new(Code::WrongState, format!("task {} changed meanwhile: see task_status, and send it again", task.id)));
                        }
                        save_task(conn, &task);
                        Ok((task, still))
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| match judged {
                None => this.revise_or_say(call, id, amendment, words, cx),
                Some(Err(refusal)) => call.answer(Err(refuse(refusal))),
                Some(Ok((task, still))) => {
                    let mut note = "judged again on the new scope; its worker was not asked for anything".to_owned();
                    if !silent {
                        note.push_str(" and was not sent your message: send it by itself if there is more for it to do");
                    }
                    if still.is_empty() && task.stop_reason().is_some() {
                        note.push_str(". Baaz stopped it before it reported, so task_land asks the person");
                    }
                    call.answer(Ok(json!({"task": task.id, "status": task.status.as_str(), "scope": task.scope, "still_outside": still, "note": note})));
                    this.refresh_workers(&task.lead_session, cx);
                    if task.status == Status::Passed {
                        this.release_ended_worker(&task, cx);
                        this.task_settled(task, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// The lead's words to its task's worker, with what it revises.
    fn revise_or_say(&mut self, call: PaneCall, id: String, amendment: Option<Revision>, words: String, cx: &mut Context<Self>) {
        let lead = call.session.clone();
        let root = call.root.clone();
        let amended = amendment.is_some();
        let answer = words.clone();
        let billing: HashMap<String, provider::BillingMode> = self.provider_statuses(cx).iter().map(|s| (s.provider.as_str().to_owned(), baaz_core::billing::mode_from_status(s.provider, Some(s)).unwrap_or_default())).collect();
        cx.spawn(async move |this, cx| {
            // A worker nobody has open hears nothing: it is opened first. A
            // watched session is the person's own, and is not.
            let (key, mine) = (id.clone(), lead.clone());
            let to_reach = cx
                .background_spawn(async move { with_db(move |conn| crate::db::tasks::load(conn, &key).ok().flatten()).flatten() })
                .await
                .filter(|t| t.lead_session == mine && t.worker_session.is_some() && !t.watched && !matches!(t.status, Status::Stopped | Status::Landed) && !(amended && matches!(t.status, Status::Passed | Status::Failed)));
            if let Some(task) = to_reach {
                let (tx, rx) = futures::channel::oneshot::channel();
                let _ = this.update(cx, |this, cx| this.reach_worker(&task, move |_, opened, _| drop(tx.send(opened)), cx));
                if let Ok(Err(why)) = rx.await {
                    return call.answer(Err(refuse(Refusal::new(Code::WrongState, format!("its worker's session could not be opened, so nothing was sent: {why}")))));
                }
            }
            let found = cx
                .background_spawn(async move {
                    with_db(move |conn| -> Result<(Task, Task, String), Refusal> {
                        let mut task = crate::db::tasks::load(conn, &id).ok().flatten().ok_or_else(|| Refusal::new(Code::NotFound, "no such task"))?;
                        if task.lead_session != lead {
                            return Err(Refusal::new(Code::NotYours, format!("task {} is another session's", task.id)));
                        }
                        if task.worker_session.is_none() {
                            return Err(Refusal::new(Code::WrongState, format!("task {} has no worker yet ({})", task.id, task.status.as_str())));
                        }
                        let mut words = words;
                        let before = task.clone();
                        // What it says answers the question the task waits on.
                        let answered = task.answered(now()).is_some();
                        if let Some((mut amendment, budget)) = amendment {
                            let most = Budget::most(billing.get(&task.provider).copied().unwrap_or_default());
                            let minutes = |m: u64| u32::try_from(m).unwrap_or(u32::MAX);
                            // The ceiling is on what the lead names. More than
                            // that is the person's to give, and stays.
                            amendment.budget = budget.map(|(tokens, mins)| Budget {
                                tokens: tokens.map_or(task.budget.tokens, |t| t.min(most.tokens.max(task.budget.tokens))),
                                minutes: mins.map_or(task.budget.minutes, |m| minutes(m).min(most.minutes.max(task.budget.minutes))),
                            });
                            let past_the_ceiling = budget.is_some_and(|(tokens, mins)| tokens.is_some_and(|t| t > most.tokens) || mins.is_some_and(|m| minutes(m) > most.minutes));
                            task.amend(&amendment, now()).map_err(|refusal| match refusal.code {
                                Code::OverBudget if past_the_ceiling => Refusal::new(
                                    Code::OverBudget,
                                    format!("{}. You may give a task at most {} tokens and {} minutes in all; the person can give it more, from the \u{22ef} menu of its session", refusal.message, core::token_words(most.tokens), most.minutes),
                                ),
                                _ => refusal,
                            })?;
                            words.push_str(&amendment.told(&task));
                        }
                        if amended || answered {
                            crate::db::tasks::save(conn, &task).map_err(|e| Refusal::new(Code::WrongState, e.to_string()))?;
                        }
                        Ok((task, before, words))
                    })
                    .unwrap_or_else(|| Err(Refusal::new(Code::WrongState, "Baaz's database is not open")))
                })
                .await;
            let outcome = match found {
                Err(refusal) => Err(refuse(refusal)),
                Ok((task, before, words)) => {
                    let worker = task.worker_session.clone().unwrap_or_default();
                    let delivered = this
                        .update(cx, |this, cx| {
                            // docs/90 12.3: a watched session that was given
                            // more than its lead has is the person's again.
                            let root = std::path::Path::new(&root);
                            if let Some(WakeAsk { why, .. }) = task.watched.then(|| this.why_ask_to_wake(&task.lead_session, root, &worker, cx)).flatten() {
                                return Err(refuse(Refusal::new(Code::MorePermitted, format!("{why} Use session_send, which asks the person"))));
                            }
                            this.deliver_from(&task.lead_session, &worker, &words, cx)
                        })
                        .unwrap_or_else(|_| Err("the window closed".into()));
                    // Its question is answered: the person is not asked.
                    if let Some(question) = before.question.as_ref().filter(|_| delivered.is_ok()) {
                        let said = format!("Its lead answered: {answer}");
                        let _ = this.update(cx, |this, cx| this.settle_question_cards(&task, &question.card, &said, cx));
                    }
                    // Its worker was not reached: it stands as it did.
                    if delivered.is_err() && task.status != before.status {
                        cx.background_spawn(async move { with_db(move |conn| save_task(conn, &before)) }).await;
                    } else if task.status != before.status {
                        let _ = this.update(cx, |this, cx| this.serve_again(&task, cx));
                    }
                    let _ = this.update(cx, |this, cx| this.refresh_workers(&task.lead_session, cx));
                    delivered.map(|mut v| {
                        if amended {
                            v["status"] = json!(task.status.as_str());
                            v["budget"] = json!({"tokens": task.budget.tokens, "minutes": task.budget.minutes, "used_tokens": task.used_tokens});
                            v["criteria"] = json!(task.criteria.iter().map(|c| c.text.clone()).collect::<Vec<_>>());
                            v["scope"] = json!(task.scope);
                        }
                        v
                    })
                }
            };
            call.answer(outcome);
        })
        .detach();
    }

    /// `session_watch`: existing sessions become the caller's tasks, so
    /// the verdict (14.5) and the land (14.8) apply to them.
    pub(super) fn session_watch_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let sessions = texts(&call.params, "sessions");
        if sessions.is_empty() {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the sessions to watch"))));
        }
        if call.params.get("notify").and_then(Value::as_bool).unwrap_or(false) {
            let answer = self.watch_for_notice(&call.session, &sessions, cx);
            return call.answer(answer);
        }
        let mut tasks = Vec::new();
        for session in &sessions {
            if session == &call.session {
                return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "a session cannot watch itself"))));
            }
            let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), session, cx) else {
                return call.answer(Err(refuse(Refusal::new(Code::NotFound, format!("session {session} is not open in Baaz")))));
            };
            // docs/90 12.3: a lead steers its tasks as their lead, so a
            // session it may not wake by itself does not become one.
            if let Some(WakeAsk { why, .. }) = self.why_ask_to_wake(&call.session, &call.root, session, cx) {
                return call.answer(Err(refuse(Refusal::new(Code::MorePermitted, format!("{why} It cannot become your task: watch it with notify, or send it a message with session_send, which asks the person")))));
            }
            let rt = runtime.read(cx);
            let workspace = rt.workspace_path().to_owned();
            let title = self.session_list.read(cx).sessions.iter().find(|row| &row.id == session).map(|row| row.label.clone()).unwrap_or_else(|| session.clone());
            tasks.push(Task {
                id: format!("task-{}", uuid::Uuid::new_v4().simple()),
                lead_session: call.session.clone(),
                worker_session: Some(session.clone()),
                provider: rt.provider_kind().as_str().to_owned(),
                worktree: Self::in_worktree(&workspace).then_some(workspace),
                status: Status::Running,
                title,
                check: text(&call.params, "check"),
                watched: true,
                created_at: now(),
                updated_at: now(),
                started_at: Some(now()),
                ..Task::blank()
            });
        }
        // docs/90 12.9: Baaz runs the check itself.
        let agreed = self.agree_check(&call.session, &call.root, text(&call.params, "check"), cx);
        cx.spawn(async move |this, cx| {
            let Some(asker) = Asker::agreed(call, agreed, &this, cx).await else { return };
            let _ = this.update(cx, |this, cx| this.watch_as_tasks(asker, tasks, cx));
        })
        .detach();
    }

    /// The watched sessions become the asker's tasks.
    pub(super) fn watch_as_tasks(&mut self, asker: Asker, mut tasks: Vec<Task>, cx: &mut Context<Self>) {
        for task in &mut tasks {
            // Working or done as it is now: the person may have answered
            // long after the call.
            let working = task.worker_session.as_deref().is_some_and(|worker| self.registry.find_runtime(self.active.as_ref(), worker, cx).is_some_and(|rt| rt.read(cx).working()));
            task.status = if working { Status::Running } else { Status::Reported };
            if let Some(worker) = &task.worker_session {
                self.registry.orchestra.workers.insert(worker.clone(), task.id.clone());
                let lead = task.lead_session.clone();
                self.session_list.update(cx, |list, cx| list.set_worker_lead(worker, &lead, cx));
            }
        }
        let rows: Vec<Value> = tasks.iter().map(|t| task_summary(t, None)).collect();
        let lead = asker.call().session.clone();
        asker.answer_in(Ok(json!({"watching": rows})), self, cx);
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    let state = crate::store::support_dir();
                    let mut saved = Vec::new();
                    for mut task in tasks {
                        // A watched worktree counts its commits from where it
                        // was cut.
                        if let Some(folder) = &task.worktree {
                            task.base = baaz_core::worktrees::by_path(&state, std::path::Path::new(folder)).map(|w| w.base);
                        }
                        let effect = (task.status == Status::Reported).then_some(Effect::Check);
                        let row = task.clone();
                        with_db(move |conn| crate::db::tasks::save_with(conn, &row, effect.as_ref()).ok());
                        saved.push(task);
                    }
                    saved
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.refresh_workers(&lead, cx);
                // A watched session already idle is checked at once (14.5).
                for task in saved.into_iter().filter(|t| t.status == Status::Reported) {
                    this.check_task(task, cx);
                }
            });
        })
        .detach();
    }

    /// `task_wait`: up to 60 seconds for a task to settle (short only: a
    /// lead is woken when a task settles, 14.6).
    pub(super) fn task_wait_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let Some(id) = text(&call.params, "task") else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the task"))));
        };
        let seconds = call.params.get("seconds").and_then(Value::as_u64).unwrap_or(30).clamp(1, 60);
        let lead = call.session.clone();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
                    loop {
                        let (id2, lead2) = (id.clone(), lead.clone());
                        let found = with_db(move |conn| crate::db::tasks::load(conn, &id2).ok().flatten()).flatten();
                        match found {
                            None => break (call.answer(Err(refuse(Refusal::new(Code::NotFound, format!("no task {id}"))))), None),
                            Some(task) if task.lead_session != lead2 => {
                                break (call.answer(Err(refuse(Refusal::new(Code::NotYours, format!("task {id} is another session's"))))), None)
                            }
                            Some(task) if task.status.settled() || std::time::Instant::now() >= deadline => {
                                let mut v = task_summary(&task, None);
                                if !task.status.settled() {
                                    v["note"] = json!("not settled yet; end your turn: you are woken when it settles");
                                }
                                break (call.answer(Ok(v)), Some(task));
                            }
                            Some(_) => std::thread::sleep(std::time::Duration::from_millis(500)),
                        }
                    }
                })
                .await;
            // docs/90 1.8: the lead has read the ended task; its worker lets go.
            if let (_, Some(task)) = read {
                let _ = this.update(cx, |this, cx| this.release_ended_workers(std::slice::from_ref(&task), cx));
                cx.background_spawn(async move { super::reports::note_heard(vec![task]) }).await;
            }
        })
        .detach();
    }
}
