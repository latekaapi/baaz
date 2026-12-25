//! A worker's report and escalation, the task check, waking the lead and letting ended workers go.
use super::*;

impl Harness {
    /// `report`: the worker says it is done; Baaz checks (14.5).
    pub(super) fn report_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let caller = call.session.clone();
        let params = call.params.clone();
        cx.spawn(async move |this, cx| {
            let reported = cx
                .background_spawn(async move {
                    let mut task = worker_task(caller)?;
                    task.accepts_report(task.generation)?;
                    let claims: Vec<core::Claim> = params.get("criteria").and_then(|c| serde_json::from_value(c.clone()).ok()).unwrap_or_default();
                    let mut report = json!({"result": params.get("result").cloned().unwrap_or(Value::Null), "criteria": claims});
                    if task.role.writes() {
                        core::match_claims(&task.criteria, &claims)?;
                    } else if task.role == core::Role::Reviewer || params.get("outcome").is_some_and(|o| !o.is_null()) {
                        // Plan 101 V1: a review has a result, not only a
                        // report. Its claims may name its own criteria or
                        // those of the work it read.
                        let said = json!({"outcome": params.get("outcome"), "findings": params.get("findings").filter(|f| !f.is_null()).cloned().unwrap_or(json!([])), "not_checked": texts(&params, "not_checked")});
                        let review: core::Review = serde_json::from_value(said)
                            .map_err(|_| Refusal::new(Code::BadArgument, "say outcome: accept, or hold when the work must not land as it is; findings is a list of {severity, criterion, where, evidence}"))?;
                        if let (Some(report), Ok(Value::Object(review))) = (report.as_object_mut(), serde_json::to_value(&review)) {
                            report.extend(review);
                        }
                    }
                    task.file_report(report);
                    task.move_to(Status::Reported, now())?;
                    let saved = task.clone();
                    with_db(move |conn| crate::db::tasks::save_with(conn, &saved, Some(&Effect::Check)).ok());
                    Ok::<Task, Refusal>(task)
                })
                .await;
            match reported {
                Ok(task) => {
                    call.answer(Ok(json!({"reported": task.id, "note": "Baaz checks the work now; you may be asked to fix something"})));
                    let _ = this.update(cx, |this, cx| this.check_task(task, cx));
                }
                Err(refusal) => call.answer(Err(refuse(refusal))),
            }
        })
        .detach();
    }

    /// `escalate`: the task pauses on its worker's question. By default the
    /// lead hears it and answers with `task_send`; `to: "person"` puts it on
    /// a card in the lead's transcript and the worker's.
    pub(super) fn escalate_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let Some(question) = text(&call.params, "question") else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "ask a question"))));
        };
        let to = match text(&call.params, "to").as_deref() {
            None | Some("lead") => Asked::Lead,
            Some("person") => Asked::Person,
            Some(other) => return call.answer(Err(refuse(Refusal::new(Code::BadArgument, format!("to is lead or person, not {other}"))))),
        };
        let options = texts(&call.params, "options");
        let caller = call.session.clone();
        cx.spawn(async move |this, cx| {
            let paused = cx
                .background_spawn(async move {
                    let mut task = worker_task(caller)?;
                    let at = now();
                    task.ask(Question { text: question, options, to, card: format!("escalation-{}-{at}", task.id) }, at)?;
                    let saved = task.clone();
                    with_db(move |conn| save_task(conn, &saved));
                    Ok::<Task, Refusal>(task)
                })
                .await;
            match paused {
                Ok(task) => {
                    let whom = if to == Asked::Person { "the person" } else { "your lead" };
                    call.answer(Ok(json!({"escalated": task.id, "note": format!("{whom} is asked; stop here and wait for the answer")})));
                    let _ = this.update(cx, |this, cx| {
                        this.refresh_workers(&task.lead_session, cx);
                        this.show_question(&task, cx);
                        this.wake_lead(&task.lead_session, cx);
                    });
                }
                Err(refusal) => call.answer(Err(refuse(refusal))),
            }
        })
        .detach();
    }

    /// The card of the question `task` asks the person, in its lead's
    /// transcript and its worker's, each where it is open. One already up
    /// can be answered there again (a reopened session draws it, and knows
    /// nothing of it).
    fn show_question(&mut self, task: &Task, cx: &mut Context<Self>) {
        let Some(question) = task.question.as_ref().filter(|q| q.to == Asked::Person) else { return };
        for session in [Some(task.lead_session.clone()), task.worker_session.clone()].into_iter().flatten() {
            if let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), &session, cx) {
                if runtime.read(cx).history_loading() {
                    continue;
                }
                runtime.update(cx, |rt, cx| rt.post_escalation(&question.card, &task.id, &format!("{} asks", task.title), &question.text, question.options.clone(), cx));
            }
        }
    }

    /// `session` opened, or its history arrived: the questions waiting on
    /// the person show in it again, and a lead hears what settled while it
    /// was closed.
    pub(crate) fn catch_up_session(&mut self, session: &str, cx: &mut Context<Self>) {
        if crate::runtime::captures() {
            return;
        }
        let session = session.to_owned();
        cx.spawn(async move |this, cx| {
            let key = session.clone();
            let tasks = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut tasks = crate::db::tasks::for_lead(conn, &key).unwrap_or_default();
                        tasks.extend(crate::db::tasks::for_worker(conn, &key).ok().flatten());
                        tasks
                    })
                    .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                for task in &tasks {
                    this.show_question(task, cx);
                }
                let stopped = this.registry.orchestra.waking.get(&session) == Some(&Waking::Stopped);
                if !stopped && tasks.iter().any(|task| task.lead_session == session && task.unheard()) {
                    this.wake_lead(&session, cx);
                }
            });
        })
        .detach();
    }

    /// The person answered a worker's question, or skipped it (`None`): the
    /// worker is brought to where it hears, both cards settle, it hears the
    /// answer, the task runs again, and the lead is told what was said. A
    /// worker that cannot be opened leaves the question as it stood.
    pub(crate) fn escalation_answered(&mut self, task_id: &str, card_id: &str, answer: Option<&str>, cx: &mut Context<Self>) {
        let id = task_id.to_owned();
        let (card, words) = (card_id.to_owned(), answer.map(str::to_owned));
        cx.spawn(async move |this, cx| {
            let key = id.clone();
            let asked = cx.background_spawn(async move { with_db(move |conn| crate::db::tasks::load(conn, &key).ok().flatten()).flatten() }).await;
            let not_sent = |this: &mut Self, why: String, cx: &mut Context<Self>| {
                this.overlays.update(cx, |overlays, cx| overlays.toast("Your answer was not sent", why, cx));
            };
            let Some(task) = asked.filter(|task| task.status == Status::NeedsYou && task.question.is_some()) else {
                let _ = this.update(cx, |this, cx| not_sent(this, "The question was answered already.".to_owned(), cx));
                return;
            };
            let (tx, rx) = futures::channel::oneshot::channel();
            let _ = this.update(cx, |this, cx| this.reach_worker(&task, move |_, opened, _| drop(tx.send(opened)), cx));
            if let Ok(Err(why)) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    not_sent(this, format!("The worker's session could not be opened: {why}"), cx);
                    this.show_question(&task, cx);
                });
                return;
            }
            let answered = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut task = crate::db::tasks::load(conn, &id).ok().flatten()?;
                        let question = task.answered(now())?;
                        // A failed save still goes on: the person's answer
                        // or the fix-up reaches the worker, and the block
                        // says the status was not saved (N-02).
                        save_task(conn, &task);
                        Some((task, question))
                    })
                    .flatten()
                })
                .await;
            let Some((task, question)) = answered else { return };
            let _ = this.update(cx, |this, cx| {
                this.serve_again(&task, cx);
                this.refresh_workers(&task.lead_session, cx);
                let shown = words.clone().unwrap_or_else(|| "Skipped.".to_owned());
                for session in [Some(task.lead_session.clone()), task.worker_session.clone()].into_iter().flatten() {
                    if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &session, cx) {
                        runtime.update(cx, |rt, cx| rt.settle_escalation_card(&card, aui_protocol::Answer { selected: Vec::new(), other: Some(shown.clone()) }, cx));
                    }
                    // docs/90 6.9: both rows stand down off the answered card.
                    this.sync_row_live(&session, false, cx);
                }
                let (told, copied) = match &words {
                    Some(words) => (format!("The person answered your question: {words}"), format!("the person answered it: {words}")),
                    None => (
                        "The person skipped your question. Do what you think is best, and say in your report what you chose.".to_owned(),
                        "the person skipped it, so the worker decides".to_owned(),
                    ),
                };
                if let Some(runtime) = task.worker_session.as_deref().and_then(|w| this.registry.find_runtime(this.active.as_ref(), w, cx)) {
                    runtime.update(cx, |rt, cx| rt.send_or_queue(baaz_core::origin::from_baaz(&told), cx));
                }
                this.tell_lead(&task.lead_session, format!("\"{}\" ({}) asked \"{}\", and {copied}. Nothing is needed from you.", task.title, task.id, question.text), cx);
            });
        })
        .detach();
    }

    /// The verdict: for a writer, a commit exists, the diff
    /// stays in scope, and the check passes; for a reviewer or helper, its
    /// report is the verdict. A failing check gets one automatic fix-up
    /// turn with the failing tail, then needs the person; one that fails on
    /// its scope alone gets none, since the scope may be wrong. A check that
    /// could not run (a missing tool) is Baaz's and is never sent to the
    /// worker ([`super::worker_work::run_task_check`]). Off the UI thread; the
    /// check runs in the task's worktree with the lead's dependencies cloned in,
    /// one at a time per project (under the worker's own mode,
    /// which already ran its commands there).
    pub(crate) fn check_task(&mut self, task: Task, cx: &mut Context<Self>) {
        // Stopped before it reported, and Baaz closed before it was judged.
        if task.status == Status::NeedsYou {
            return self.settle_stop(task, cx);
        }
        cx.spawn(async move |this, cx| {
            let lead_root = this.update(cx, |this, cx| this.session_workspace(&task.lead_session, cx)).ok().map(std::path::PathBuf::from);
            // docs/90 12.9: a check the task does not name is the project's,
            // and the person agrees to one its file declares.
            let counted = task.clone();
            let runs = cx.background_spawn(async move { counted.role.writes() && commits_of(&counted) != Ok(0) }).await;
            let check = match task.check.clone() {
                Some(command) => Ok(baaz_core::checks::Check::Command(command)),
                None if runs => {
                    let dir = std::path::PathBuf::from(task.worktree.clone().unwrap_or_default());
                    match this.update(cx, |this, cx| this.project_check(task.lead_session.clone(), dir, cx)) {
                        Ok(asked) => asked.await,
                        Err(_) => return,
                    }
                }
                None => Ok(baaz_core::checks::Check::Parse),
            };
            let had = task.clone();
            let (mut task, fixup) = cx.background_spawn(async move { judge(task, lead_root.as_deref(), check) }).await;
            // Plan 101 V4: its screens as they are now, in the same verdict.
            if fixup.is_none() {
                let Ok(walked) = this.update(cx, |this, cx| this.walk_after(task, cx)) else { return };
                task = walked.await;
            }
            let judged = task.clone();
            let saved = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut task = judged;
                        if let Some(row) = crate::db::tasks::load(conn, &task.id).ok().flatten() {
                            // Stopped, or on a new attempt, while it was
                            // judged and its screens captured.
                            if row.generation != had.generation || (row.status == Status::Stopped && had.status != Status::Stopped) {
                                crate::baaz_log!("orchestra: {} moved on while its report was judged; the judgement is dropped", task.id);
                                judged_once(conn, &task.id);
                                return None;
                            }
                            task.keep_given(&had, &row, now());
                        }
                        save_task(conn, &task);
                        judged_once(conn, &task.id);
                        Some(task)
                    })
                })
                .await;
            let task = match saved {
                Some(Some(task)) => task,
                Some(None) => {
                    let _ = this.update(cx, |this, cx| this.refresh_workers(&task.lead_session, cx));
                    return;
                }
                None => task,
            };
            let _ = this.update(cx, |this, cx| {
                this.refresh_workers(&task.lead_session, cx);
                if let Some(text) = fixup {
                    if let Some(runtime) = task.worker_session.as_deref().and_then(|w| this.registry.find_runtime(this.active.as_ref(), w, cx)) {
                        runtime.update(cx, |rt, cx| rt.send_or_queue(text, cx));
                    }
                } else {
                    this.task_settled(task, cx);
                }
            });
        })
        .detach();
    }

    /// Plan 101 F8: Baaz stopped `task` before it reported (its budget, its
    /// time, a quiet worker, turns that failed). A writer's commits are
    /// judged and its uncommitted files saved ([`worker_work::judge_stop`]), and only then
    /// is the lead woken, so the wake says what there is to take. The
    /// person or the lead may have moved the task on meanwhile: then the
    /// judgement is dropped, and they are not told of a stop that is over.
    pub(crate) fn settle_stop(&mut self, task: Task, cx: &mut Context<Self>) {
        if !task.role.writes() || task.worktree.is_none() || task.verdict.as_ref().is_some_and(|v| v.get("judged").is_some()) {
            // Nothing to judge, so no judgement is owed after a restart.
            let id = task.id.clone();
            cx.background_spawn(async move { with_db(move |conn| judged_once(conn, &id)); }).detach();
            return self.task_settled(task, cx);
        }
        let lead_root = std::path::PathBuf::from(self.session_workspace(&task.lead_session, cx));
        cx.spawn(async move |this, cx| {
            let settled = cx
                .background_spawn(async move {
                    let mut task = task;
                    loop {
                        let judged = super::worker_work::judge_stop(&task, Some(&lead_root));
                        let was = task.clone();
                        let current = with_db(move |conn| {
                            let mut current = crate::db::tasks::load(conn, &was.id).ok().flatten()?;
                            let moved_on = current.status != Status::NeedsYou || current.generation != was.generation || current.verdict != was.verdict;
                            let given = (&current.scope, &current.criteria) != (&was.scope, &was.criteria);
                            // Owed still: the check of a report made meanwhile,
                            // or another look at what it was given meanwhile.
                            if current.status != Status::Reported && (moved_on || !given) {
                                judged_once(conn, &was.id);
                            }
                            if moved_on {
                                crate::baaz_log!("orchestra: {} moved on while its stop was judged; the judgement is dropped", was.id);
                                return None;
                            }
                            // Given another scope or criteria meanwhile: judged on those.
                            if !given {
                                current.verdict = Some(judged);
                                save_task(conn, &current);
                            }
                            Some(current)
                        })
                        .flatten()?;
                        if (&current.scope, &current.criteria) == (&task.scope, &task.criteria) {
                            return Some(current);
                        }
                        task = current;
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(task) = settled {
                    this.refresh_workers(&task.lead_session, cx);
                    this.task_settled(task, cx);
                }
            });
        })
        .detach();
    }

    /// Start the tasks of `lead` whose last wait is over: what they come
    /// after was landed on the person's yes, or marked as merged. No wake:
    /// the lead (or the person) did that itself.
    pub(crate) fn release_waiting(&mut self, lead: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let released = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let all = crate::db::tasks::load_all(conn).unwrap_or_default();
                        queue_ready(conn, &all, |task| task.lead_session == lead)
                    })
                    .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| this.start_released(released, cx));
        })
        .detach();
    }

    fn start_released(&mut self, released: Vec<Task>, cx: &mut Context<Self>) {
        for t in released {
            let root = self.session_workspace(&t.lead_session, cx);
            let mode = self
                .registry
                .find_runtime(self.active.as_ref(), &t.lead_session, cx)
                .and_then(|rt| worker_mode(&t, rt.read(cx).mode()))
                .unwrap_or(aui_protocol::PermissionMode::DenyUnmatched);
            self.start_worker(t, mode, root, cx);
        }
    }

    /// A task settled: tasks waiting on it start without the
    /// lead, carrying its report and branch, and the lead is woken for it.
    pub(crate) fn task_settled(&mut self, task: Task, cx: &mut Context<Self>) {
        let lead = task.lead_session.clone();
        if matches!(task.status, Status::Stopped | Status::Failed) {
            let ended = task.clone();
            cx.background_spawn(async move { release_task_worktree(&crate::store::support_dir(), &ended) }).detach();
        }
        cx.spawn(async move |this, cx| {
            let released = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut all = crate::db::tasks::load_all(conn).unwrap_or_default();
                        // A review settles the lines of the work it read,
                        // and work judged again keeps its reviews.
                        for at in 0..all.len() {
                            if all[at].id != task.id && !task.reads(&all[at].id) {
                                continue;
                            }
                            let mut read = all[at].clone();
                            if core::settle_reviews(&mut read, &all) {
                                save_task(conn, &read);
                                all[at] = read;
                            }
                        }
                        queue_ready(conn, &all, |waiting| waiting.after.contains(&task.id))
                    })
                    .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.refresh_workers(&lead, cx);
                this.start_released(released, cx);
                this.wake_lead(&lead, cx);
            });
        })
        .detach();
    }

    /// Tell the lead what it has not heard of its tasks, in one message
    /// written as it goes out, and heard once a turn starts on it. Mid-turn it waits for the turn to end
    /// ([`Self::lead_turn_ended`]), and takes what settles meanwhile along;
    /// a closed lead hears it when it opens ([`Self::catch_up_session`]).
    pub(crate) fn wake_lead(&mut self, lead: &str, cx: &mut Context<Self>) {
        let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), lead, cx) else { return };
        let (busy, starting) = (runtime.read(cx).turn.busy(), runtime.read(cx).is_starting());
        let waking = &mut self.registry.orchestra.waking;
        let mut tries = 0;
        match waking.get_mut(lead) {
            Some(Waking::Writing { again, .. }) => return *again = true,
            Some(Waking::Sent { again, .. }) if busy || starting => return *again = true,
            Some(Waking::Stopped) if busy => return,
            _ if busy => return drop(waking.insert(lead.to_owned(), Waking::Due)),
            // What was sent was refused.
            Some(Waking::Sent { tries: before, .. }) => tries = *before + 1,
            _ => {}
        }
        waking.insert(lead.to_owned(), Waking::Writing { again: false, tries });
        let lead = lead.to_owned();
        cx.spawn(async move |this, cx| {
            let key = lead.clone();
            let mine = cx.background_spawn(async move { with_db(move |conn| crate::db::tasks::for_lead(conn, &key).unwrap_or_default()).unwrap_or_default() }).await;
            let _ = this.update(cx, |this, cx| {
                // The turn it follows failed meanwhile: it waits, too.
                let Some(Waking::Writing { again, tries }) = this.registry.orchestra.waking.get(&lead).cloned() else { return };
                this.registry.orchestra.waking.remove(&lead);
                let news: Vec<Task> = mine.iter().filter(|t| t.unheard()).cloned().collect();
                if news.is_empty() {
                    if again {
                        this.wake_lead(&lead, cx);
                    }
                    return;
                }
                let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &lead, cx) else { return };
                // A turn started while this was written: after it, then.
                if runtime.read(cx).turn.busy() {
                    this.registry.orchestra.waking.insert(lead, Waking::Due);
                    return;
                }
                let words = wake_text(&news, &mine);
                this.registry.orchestra.waking.insert(lead.clone(), Waking::Sent { news: news.clone(), again, at: now(), tries });
                runtime.update(cx, |rt, cx| rt.send_or_queue(words, cx));
                // docs/90 1.8: the wake carries every ended task's result.
                this.release_ended_workers(&news, cx);
            });
        })
        .detach();
    }

    /// A turn of `session` started on `prompt`. On the wake that was sent,
    /// its lead has heard, unless the turn fails ([`Self::lead_turn_failed`]);
    /// on the person's own words after they stopped it, or after such a
    /// failure, what was due is told once this turn ends.
    pub(crate) fn lead_turn_began(&mut self, session: &str, prompt: &str, cx: &mut Context<Self>) {
        let orchestra = &mut self.registry.orchestra;
        orchestra.told.remove(session);
        let is_wake = prompt.is_empty() || WAKES.iter().any(|head| prompt.contains(head));
        let (news, again) = match orchestra.waking.remove(session) {
            Some(Waking::Sent { news, again, .. }) if is_wake => (news, again),
            // The person had the failed one sent again.
            Some(Waking::Failed { news, .. }) if is_wake && !prompt.is_empty() => (news, false),
            Some(Waking::Stopped | Waking::Failed { .. }) => return drop(orchestra.waking.insert(session.to_owned(), Waking::Due)),
            Some(other) => return drop(orchestra.waking.insert(session.to_owned(), other)),
            None => return,
        };
        if again {
            orchestra.waking.insert(session.to_owned(), Waking::Due);
        }
        orchestra.told.insert(session.to_owned(), news.clone());
        cx.background_spawn(async move { note_heard(news) }).detach();
    }

    /// The turn of `session` ended: what settled during it is told now, and
    /// what was sent and refused is told again.
    pub(crate) fn lead_turn_ended(&mut self, session: &str, cx: &mut Context<Self>) {
        if matches!(self.registry.orchestra.waking.get(session), Some(Waking::Due | Waking::Sent { .. })) {
            self.wake_lead(session, cx);
        }
    }

    /// The latest turn of `session` failed. A wake it started on was not
    /// heard, and is told again after a while, with whatever settled since:
    /// what is being written already would only fail the same way.
    pub(crate) fn lead_turn_failed(&mut self, session: &str, cx: &mut Context<Self>) {
        let orchestra = &mut self.registry.orchestra;
        let told = orchestra.told.remove(session);
        let failed = |news: &Vec<Task>| Waking::Failed { news: news.clone(), at: now() };
        match (orchestra.waking.get_mut(session), &told) {
            // The next one left already: this is told after it.
            (Some(Waking::Sent { again, .. }), Some(_)) => *again = true,
            (Some(waking), _) if matches!(waking, Waking::Sent { .. }) => {
                if let Waking::Sent { news, .. } = &*waking {
                    *waking = failed(news);
                }
            }
            (Some(Waking::Stopped), _) | (_, None) => {}
            (_, Some(news)) => drop(orchestra.waking.insert(session.to_owned(), failed(news))),
        }
        if let Some(told) = told {
            crate::baaz_log!("orchestra: the turn that told {session} of {} task(s) failed; it is told again", told.len());
            cx.background_spawn(async move {
                with_db(move |conn| {
                    if let Err(why) = crate::db::tasks::unheard(conn, &told) {
                        crate::baaz_log!("orchestra: what a lead did not hear was not saved ({why})");
                    }
                });
            })
            .detach();
        }
    }

    /// The person stopped the turn of `session`: a wake due when it ends is
    /// held (A-051: Stop stops what waits, too).
    pub(crate) fn lead_stopped(&mut self, session: &str) {
        if let Some(waking @ Waking::Due) = self.registry.orchestra.waking.get_mut(session) {
            *waking = Waking::Stopped;
        }
    }

    /// docs/90 1.8: a worker whose task ended — passed, failed,
    /// stopped or landed — lets go of its CLI once its lead has the result:
    /// its runtime leaves the registry and its lane hangs up. A worker on
    /// screen (in the centre, or open beside its lead) stays until it is
    /// left; one that needs the person stays. Reopening the worker later
    /// resumes it like any stored session; a fix asked for in it reopens its
    /// task as before.
    pub(crate) fn release_ended_workers(&mut self, tasks: &[Task], cx: &mut Context<Self>) {
        for task in tasks {
            // docs/90 a worker reports while its turn still runs; let
            // go then, its chat kept a "Stopped" nobody asked for and lost
            // its closing words. It goes once the turn has ended.
            let Some(worker) = task.worker_session.as_deref() else { continue };
            let reported = matches!(task.status, Status::Passed | Status::Failed | Status::Landed);
            if reported && self.worker_in_turn(worker, cx) && self.registry.orchestra.ending.insert(worker.to_owned()) {
                self.release_after_turn(task.id.clone(), worker.to_owned(), cx);
            }
            if !self.registry.orchestra.ending.contains(worker) {
                self.release_ended_worker(task, cx);
            }
        }
    }

    pub(crate) fn worker_in_turn(&self, worker: &str, cx: &Context<Self>) -> bool {
        self.registry.find_runtime(self.active.as_ref(), worker, cx).is_some_and(|rt| rt.read(cx).turn.busy())
    }

    pub(super) fn release_ended_worker(&mut self, task: &Task, cx: &mut Context<Self>) {
        if !matches!(task.status, Status::Passed | Status::Failed | Status::Stopped | Status::Landed) {
            return;
        }
        let Some(worker) = task.worker_session.as_deref() else { return };
        let on_screen = self.active.as_ref().is_some_and(|view| view.read(cx).rt(cx).session_id == worker)
            || self.right_pane.read(cx).worker.as_ref().is_some_and(|(view, _)| view.read(cx).rt(cx).session_id == worker);
        if on_screen {
            return;
        }
        // docs/90 5.9: the jobs the worker started in the terminal are
        // its lead's to stop from now on.
        let lead = task.lead_session.clone();
        self.terminal_host(cx).update(cx, |host, _| host.rehome_tabs(worker, &lead));
        if let Some((runtime, _view)) = self.registry.take(worker) {
            crate::baaz_log!("orchestra: {} ended ({}); releasing worker {worker}", task.id, task.status.as_str());
            runtime.update(cx, |rt, _| rt.shutdown_lane());
        }
        // docs/90 5.5: a released worker sends no more events, so its row
        // stops spinning here — one already gone (closed, or never open in
        // this run) too, whose row spun on for good.
        let before = self.session_list.read(cx).sessions.iter().find(|row| row.id == worker && row.running).cloned();
        if let Some(before) = before {
            self.session_list.update(cx, |list, _| {
                if let Some(row) = list.sessions.iter_mut().find(|row| row.id == worker) {
                    row.running = false;
                }
            });
            // The list's owner redraws the one row.
            self.invalidate_row(&before, cx);
        }
        self.registry.orchestra.workers.remove(worker);
        self.terminal_service.page_tools.set_worker_lead(worker, None);
        self.registry.resubscribe(self.active.as_ref(), cx);
    }

    /// Let `worker` go when its running turn has ended, or after a minute.
    /// Asked to fix something meanwhile, its task is no longer ended and it
    /// stays.
    pub(super) fn release_after_turn(&mut self, task: String, worker: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            for _ in 0..60 {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                let running = this.update(cx, |this, cx| this.worker_in_turn(&worker, cx));
                if !running.unwrap_or(false) {
                    break;
                }
            }
            let task = cx.background_spawn(async move { with_db(move |conn| crate::db::tasks::load(conn, &task).ok().flatten()).flatten() }).await;
            let _ = this.update(cx, |this, cx| {
                this.registry.orchestra.ending.remove(&worker);
                if let Some(task) = task {
                    this.release_ended_worker(&task, cx);
                }
            });
        })
        .detach();
    }
}

/// Queue every waiting task `of` picks whose predecessors are all done,
/// each carrying their results and where their work is; what was queued.
/// Blocking.
fn queue_ready(conn: &mut crate::db::Connection, all: &[Task], of: impl Fn(&Task) -> bool) -> Vec<Task> {
    let mut released = Vec::new();
    for waiting in all.iter().filter(|t| t.status == Status::Waiting && of(t) && t.ready(all)) {
        let mut t = waiting.clone();
        for id in t.after.clone() {
            let Some(prev) = all.iter().find(|p| p.id == id) else { continue };
            if let Some(result) = prev.report.as_ref().and_then(|r| r.get("result")).and_then(Value::as_str) {
                t.inputs.push(format!("Result of \"{}\": {result}", prev.title));
            }
            if let Some(review) = prev.review() {
                t.inputs.push(format!("\"{}\" said: {}{}", prev.title, review.words(), findings_text(&review, "\n  - ")));
            }
            match &prev.worktree {
                // Its worktree went with the land.
                Some(_) if prev.status == Status::Landed => t.inputs.push(format!("The work of \"{}\" is in this project's branch now", prev.title)),
                Some(tree) => {
                    let branch = baaz_core::git_ops::read_tree(std::path::Path::new(tree)).map(|g| g.branch).unwrap_or_default();
                    t.inputs.push(format!("\"{}\" is on branch {branch} in {tree}", prev.title));
                }
                None => {}
            }
        }
        if t.move_to(Status::Queued, now()).is_ok() && crate::db::tasks::save_with(conn, &t, Some(&Effect::Start { generation: t.generation })).is_ok() {
            released.push(t);
        }
    }
    released
}

/// A folded chain's title (docs/90 5.13): its steps in order of their
/// depth in the chain, tasks at the same depth (after the same step) named
/// once each, "A → B, C".
pub(super) fn steps_title(members: &[&Task], depth_of: &dyn Fn(&Task) -> usize) -> String {
    let mut levels: Vec<(usize, Vec<&str>)> = Vec::new();
    for t in members {
        let depth = depth_of(t);
        let at = match levels.iter().position(|(d, _)| *d == depth) {
            Some(at) => at,
            None => {
                levels.push((depth, Vec::new()));
                levels.len() - 1
            }
        };
        if !levels[at].1.contains(&t.title.as_str()) {
            levels[at].1.push(t.title.as_str());
        }
    }
    levels.sort_by_key(|(depth, _)| *depth);
    levels.iter().map(|(_, titles)| titles.join(", ")).collect::<Vec<_>>().join(" → ")
}

/// Whether a task's verdict proved any of its criteria met (A-066). A task
/// with no verdict, or a verdict with no `criteria` list, was passed by
/// something other than the criteria check and counts as proven; an empty
/// list proves nothing.
pub(super) fn some_criterion_proven(task: &Task) -> bool {
    task.judged().is_none_or(|verdict| {
        verdict.get("criteria").and_then(Value::as_array).is_none_or(|lines| lines.iter().any(|line| line["state"].as_str() == Some("met")))
    })
}

/// Whether someone who judged a finished writer's work found a criterion not
/// met: a reviewer that held it left the row saying nobody had checked.
pub(super) fn some_criterion_not_met(task: &Task) -> bool {
    task.role != core::Role::Reviewer
        && task.judged().and_then(|verdict| verdict.get("criteria")?.as_array()).is_some_and(|lines| lines.iter().any(|line| line["state"].as_str() == Some("not met")))
}

/// How much of a stopped worker's last reply a wake carries; `task_status`
/// has all of it.
const LAST_WORDS: usize = 4_000;

/// `text`, cut at `most` characters and said so.
fn capped(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}… (cut; task_status has the rest)", &text[..at]),
        None => text.to_owned(),
    }
}

/// Their lead has heard how `tasks` stand. Blocking.
pub(super) fn note_heard(tasks: Vec<Task>) {
    with_db(move |conn| {
        if let Err(why) = crate::db::tasks::heard(conn, &tasks) {
            crate::baaz_log!("orchestra: what a lead heard was not saved ({why}); it may hear it again");
        }
    });
}

/// How a settled task ended, in the words every surface uses: a review by
/// its outcome (plan 101 V1), and "passed" only with a criterion proven met
/// (A-066) — of a reviewer, never without the outcome it left out.
pub(super) fn ended_word(task: &Task) -> String {
    match (task.status, task.review()) {
        (Status::Passed | Status::Landed, Some(review)) => review.words(),
        (Status::NeedsYou, _) if task.stop_reason().is_none() && !task.out_of_scope().is_empty() => "finished, but outside its scope".to_owned(),
        (Status::Passed, None) if some_criterion_not_met(task) => "finished, not met".to_owned(),
        (Status::Passed, None) if task.role == core::Role::Reviewer || !some_criterion_proven(task) => "finished, not checked".to_owned(),
        _ => task.status.as_str().to_owned(),
    }
}

/// A review's findings, one a line behind `lead`, capped.
fn findings_text(review: &core::Review, lead: &str) -> String {
    let mut out: String = review.findings.iter().take(MOST_FINDINGS).map(|finding| format!("{lead}{}", capped(&finding.words(), FINDING_WORDS))).collect();
    if review.findings.len() > MOST_FINDINGS {
        out.push_str(&format!("{lead}and {} more (task_status has them all)", review.findings.len() - MOST_FINDINGS));
    }
    out
}

/// How many findings a wake lists, and how much of each.
const MOST_FINDINGS: usize = 20;
const FINDING_WORDS: usize = 400;

/// How a wake starts: with an answer to give only, and with work to read.
const WAKES: [&str; 2] = ["From Baaz (not the user): a worker needs your answer.", "From Baaz (not the user): your delegated tasks settled."];

/// The lead's wake-up: what is new (`news`), each with its state and
/// criteria, and which of all its tasks still go on.
pub(crate) fn wake_text(news: &[Task], all: &[Task]) -> String {
    let (asking, settled): (Vec<&Task>, Vec<&Task>) = news.iter().partition(|t| t.question.is_some());
    let mut out = format!("{}\n", WAKES[usize::from(!settled.is_empty())]);
    for task in &asking {
        let Some(question) = &task.question else { continue };
        out.push_str(&format!("\n- {} ({}, {}) asks: {}", task.title, task.provider, task.role.as_str(), question.text));
        if !question.options.is_empty() {
            out.push_str(&format!("\n    it offers: {}", question.options.join(" / ")));
        }
        out.push_str(&format!("\n    it waits until you answer with task_send (task {}); ask the person first when it is theirs to decide", task.id));
    }
    for task in settled.iter().copied() {
        out.push_str(&format!("\n- {} ({}, {}): {}", task.title, task.provider, task.role.as_str(), ended_word(task)));
        if let Some(review) = task.review() {
            out.push_str(&findings_text(&review, "\n    · "));
            if !review.not_checked.is_empty() {
                out.push_str(&format!("\n    did not look at: {}", review.not_checked.join("; ")));
            }
        }
        // Why Baaz stopped it, before what it found.
        if let Some(reason) = task.stop_reason() {
            out.push_str(&format!("\n    stopped before it reported: {reason}"));
        }
        if let Some(verdict) = task.judged() {
            if task.stop_reason().is_some() {
                if let Some(commits) = verdict["commits"].as_u64() {
                    let checked = match (commits, verdict["passed"].as_bool(), verdict["check"].as_str()) {
                        (1.., Some(true), Some(check)) => format!("; {check} passes on them"),
                        _ => String::new(),
                    };
                    out.push_str(&format!("\n    committed before that: {commits}{checked}"));
                }
            }
            if let Some(lines) = verdict.get("criteria").and_then(Value::as_array) {
                for line in lines {
                    out.push_str(&format!("\n    · {} — {} ({})", line["criterion"].as_str().unwrap_or_default(), line["state"].as_str().unwrap_or_default(), line["by"].as_str().unwrap_or_default()));
                }
            }
            out.push_str(&screens_text(task, all));
            let outside = task.out_of_scope();
            if !outside.is_empty() {
                out.push_str(&format!("\n    changed outside its scope: {}\n    if that is right, send its whole scope with task_send (task {}, amend scope): it is judged again at once and its worker does nothing{}. If not, tell the worker what to take out", outside.join(", "), task.id, if task.stop_reason().is_some() { "; task_land then asks the person" } else { "" }));
            } else if let Some(failures) = verdict.get("failures").and_then(Value::as_array).filter(|f| !f.is_empty()) {
                out.push_str(&format!("\n    failed: {}", failures.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ")));
            }
            for brought in verdict["brings_in"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                out.push_str(&format!("\n    landing it also brings in {brought}"));
            }
            if let Some(environment) = verdict.get("environment").and_then(Value::as_str) {
                out.push_str(&format!("\n    not checked: {environment}"));
            }
        }
        if let Some(kept) = task.verdict.as_ref().and_then(|verdict| verdict.get("preserved")) {
            let files: Vec<&str> = kept["files"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            out.push_str(&format!("\n    not committed, saved in {}: {}", kept["ref"].as_str().unwrap_or_default(), files.join(", ")));
        }
        if let Some(why) = task.verdict.as_ref().and_then(|verdict| verdict["preserve_failed"].as_str()) {
            out.push_str(&format!("\n    not committed: {why}"));
        }
        if let Some(report) = task.report.as_ref().filter(|report| report["taken_from_reply"] == true) {
            out.push_str("\n    it did not call report: its last reply was taken as its report");
            // Nothing else carries a stopped reviewer's findings.
            if let Some(said) = report["result"].as_str().filter(|_| task.stop_reason().is_some()) {
                out.push_str(&format!(":\n{}", capped(said, LAST_WORDS)));
            }
        }
    }
    let names: Vec<String> = all.iter().filter_map(|t| Some(format!("{} ({})", t.title, t.still_going()?))).collect();
    if !names.is_empty() {
        out.push_str(&format!("\n\nStill going: {}. You are woken again when one settles.", names.join(", ")));
    }
    if settled.is_empty() {
        return out;
    }
    out.push_str("\n\nSummarise for the person per criterion (what is proven, what is not), then land passed work with task_land if they asked for it (never by hand). Work with criteria nobody passed, or marked finished, not checked, is reviewed first (delegate with reviews), or lands on your own reason (accept_unreviewed). Do not land work a reviewer holds: have it fixed, and reviewed again. If they want work that did not pass, or that Baaz stopped before it reported, task_land asks them on Baaz's card; delegate with base goes on from it instead, and one stopped at its budget goes on itself with task_send and amend.budget (its new total). Work you merged yourself closes with task_merged. A reviewer's findings go back to the writer with task_send, not into this folder; never edit a file the person has uncommitted changes in — have the writer change it on its branch and let task_land ask.");
    out
}

/// `task`'s screens in a wake: how many, each nobody looked at, and the
/// pictures; empty with none.
fn screens_text(task: &Task, all: &[Task]) -> String {
    let looked = baaz_core::walks::looked(task, all);
    if looked.is_empty() {
        return String::new();
    }
    let mut out = format!("\n    screens: {}", baaz_core::walks::headline(&looked));
    for one in looked.iter().filter(|one| one.by.is_empty()) {
        let found = if one.found.is_empty() { String::new() } else { format!("; {}", one.found) };
        out.push_str(&format!("\n    \u{b7} {} ({}): {}{found}", one.title, one.id, one.words()));
    }
    if let Some(sheet) = task.judged().and_then(|verdict| verdict["screens"]["contact_sheet"].as_str()) {
        out.push_str(&format!("\n    before and after in one picture: {sheet}; screens_open (task {}) gives you each", task.id));
    }
    out
}

/// `task`'s check is done: a restart does not run it again.
fn judged_once(conn: &mut crate::db::Connection, task: &str) {
    for item in crate::db::tasks::pending(conn).unwrap_or_default().iter().filter(|i| i.task_id == task && i.effect == Effect::Check) {
        let _ = crate::db::tasks::mark_done(conn, item.id);
    }
}

/// The criteria under `key`: each its text, or `{text, proof}` where the lead
/// says how it is proven (plan 101 V2); without it, by its words.
pub(super) fn criteria_of(params: &Value, key: &str) -> Result<Vec<Criterion>, Refusal> {
    let Some(Value::Array(items)) = params.get(key) else {
        return Ok(texts(params, key).into_iter().map(|text| Criterion { proof: proof_for(&text), text }).collect());
    };
    let mut out = Vec::new();
    for item in items {
        let Some(said) = item.as_str().map(str::to_owned).or_else(|| text(item, "text")).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) else {
            return Err(Refusal::new(Code::BadArgument, "each criterion is its text, or {text, proof}"));
        };
        let proof = text(item, "proof").map_or_else(|| Ok(proof_for(&said)), |word| Proof::parse(&word))?;
        out.push(Criterion { text: said, proof });
    }
    Ok(out)
}

/// How a criterion will be proven, from its words: a
/// command or test is the check's, a review the reviewer's, a taste the
/// person's; anything else is not proven.
fn proof_for(text: &str) -> Proof {
    let t = text.to_lowercase();
    if ["test", "build", "compile", "lint", "pass", "exit", "runs", "check"].iter().any(|w| t.contains(w)) {
        Proof::Check
    } else if ["review", "reviewer", "approved", "correct", "accurate"].iter().any(|w| t.contains(w)) {
        Proof::Reviewer
    } else if ["you", "the user", "i like", "looks", "feel"].iter().any(|w| t.contains(w)) {
        Proof::User
    } else {
        Proof::NotProven
    }
}
