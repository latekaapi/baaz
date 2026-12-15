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
                    core::match_claims(&task.criteria, &claims)?;
                    task.report = Some(json!({"result": params.get("result").cloned().unwrap_or(Value::Null), "criteria": claims}));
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

    /// `escalate`: the task pauses for the person; the question shows as a
    /// card in the lead's transcript and the worker's.
    pub(super) fn escalate_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let Some(question) = text(&call.params, "question") else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "ask a question"))));
        };
        let options = texts(&call.params, "options");
        let caller = call.session.clone();
        cx.spawn(async move |this, cx| {
            let paused = cx
                .background_spawn(async move {
                    let mut task = worker_task(caller)?;
                    task.move_to(Status::NeedsYou, now())?;
                    let saved = task.clone();
                    with_db(move |conn| save_task(conn, &saved));
                    Ok::<Task, Refusal>(task)
                })
                .await;
            match paused {
                Ok(task) => {
                    call.answer(Ok(json!({"escalated": task.id, "note": "the person is asked; stop here and wait for their answer"})));
                    let _ = this.update(cx, |this, cx| {
                        this.refresh_workers(&task.lead_session, cx);
                        let card = format!("escalation-{}-{}", task.id, task.updated_at);
                        let header = format!("{} asks", task.title);
                        for session in [Some(task.lead_session.clone()), task.worker_session.clone()].into_iter().flatten() {
                            if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &session, cx) {
                                let (card, id, header, question, options) = (card.clone(), task.id.clone(), header.clone(), question.clone(), options.clone());
                                runtime.update(cx, |rt, cx| rt.post_escalation(&card, &id, &header, &question, options, cx));
                            }
                        }
                    });
                }
                Err(refusal) => call.answer(Err(refuse(refusal))),
            }
        })
        .detach();
    }

    /// The person answered an escalation: both cards settle, the worker
    /// hears the answer, the task runs again.
    pub(crate) fn escalation_answered(&mut self, task_id: &str, card_id: &str, answer: &str, cx: &mut Context<Self>) {
        let id = task_id.to_owned();
        let (card, words) = (card_id.to_owned(), answer.to_owned());
        cx.spawn(async move |this, cx| {
            let task = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut task = crate::db::tasks::load(conn, &id).ok().flatten()?;
                        task.move_to(Status::Running, now()).ok()?;
                        task.prodded = None;
                        // A failed save still goes on: the person's answer
                        // or the fix-up reaches the worker, and the block
                        // says the status was not saved (N-02).
                        save_task(conn, &task);
                        Some(task)
                    })
                    .flatten()
                })
                .await;
            let Some(task) = task else { return };
            let _ = this.update(cx, |this, cx| {
                this.refresh_workers(&task.lead_session, cx);
                for session in [Some(task.lead_session.clone()), task.worker_session.clone()].into_iter().flatten() {
                    if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &session, cx) {
                        runtime.update(cx, |rt, _| rt.settle_escalation_card(&card, aui_protocol::Answer { selected: Vec::new(), other: Some(words.clone()) }));
                    }
                    // docs/90 6.9: both rows stand down off the answered card.
                    this.sync_row_live(&session, false, cx);
                }
                if let Some(runtime) = task.worker_session.as_deref().and_then(|w| this.registry.find_runtime(this.active.as_ref(), w, cx)) {
                    runtime.update(cx, |rt, cx| rt.send_or_queue(baaz_core::origin::from_baaz(&format!("The person answered your question: {words}")), cx));
                }
            });
        })
        .detach();
    }

    /// The verdict: for a writer, a commit exists, the diff
    /// stays in scope, and the check passes; for a reviewer or helper, its
    /// report is the verdict. A failing check gets one automatic fix-up
    /// turn with the failing tail, then needs the person. A check that
    /// could not run (a missing tool) is Baaz's and is never sent to the
    /// worker ([`super::worker_work::run_task_check`]). Off the UI thread; the
    /// check runs in the task's worktree with the lead's dependencies cloned in,
    /// one at a time per project (under the worker's own mode,
    /// which already ran its commands there).
    pub(crate) fn check_task(&mut self, task: Task, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let lead_root = this.update(cx, |this, cx| this.session_workspace(&task.lead_session, cx)).ok().map(std::path::PathBuf::from);
            // docs/90 12.9: a check the task does not name is the project's,
            // and the person agrees to one its file declares.
            let counted = task.clone();
            let runs = cx.background_spawn(async move { counted.role.writes() && commits_of(&counted) > 0 }).await;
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
            let (task, fixup) = cx.background_spawn(async move { judge(task, lead_root.as_deref(), check) }).await;
            let saved = task.clone();
            cx.background_spawn(async move {
                with_db(move |conn| {
                    save_task(conn, &saved);
                    if let Ok(pending) = crate::db::tasks::pending(conn) {
                        for item in pending.iter().filter(|i| i.task_id == saved.id && i.effect == Effect::Check) {
                            let _ = crate::db::tasks::mark_done(conn, item.id);
                        }
                    }
                });
            })
            .await;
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

    /// A task settled: tasks waiting on it start without the
    /// lead, carrying its report and branch; the lead is woken once — when
    /// all its tasks have settled, or now when this one needs the person or
    /// failed.
    pub(crate) fn task_settled(&mut self, task: Task, cx: &mut Context<Self>) {
        let lead = task.lead_session.clone();
        let urgent = matches!(task.status, Status::NeedsYou | Status::Failed) || stopped_without_reporting(&task);
        if matches!(task.status, Status::Stopped | Status::Failed) {
            let ended = task.clone();
            cx.background_spawn(async move { release_task_worktree(&crate::store::support_dir(), &ended) }).detach();
        }
        cx.spawn(async move |this, cx| {
            let (released, wake) = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut all = crate::db::tasks::load_all(conn).unwrap_or_default();
                        // A passed review settles the reviewed tasks' reviewer-proven lines.
                        for id in core::apply_review(&task, &mut all) {
                            if let Some(t) = all.iter().find(|t| t.id == id) {
                                save_task(conn, t);
                            }
                        }
                        let mut released = Vec::new();
                        for waiting in all.iter().filter(|t| t.status == Status::Waiting && t.after.contains(&task.id) && t.ready(&all)) {
                            let mut t = waiting.clone();
                            for id in t.after.clone() {
                                if let Some(prev) = all.iter().find(|p| p.id == id) {
                                    if let Some(result) = prev.report.as_ref().and_then(|r| r.get("result")).and_then(Value::as_str) {
                                        t.inputs.push(format!("Result of \"{}\": {result}", prev.title));
                                    }
                                    if let Some(tree) = &prev.worktree {
                                        let branch = baaz_core::git_ops::read_tree(std::path::Path::new(tree)).map(|g| g.branch).unwrap_or_default();
                                        t.inputs.push(format!("\"{}\" is on branch {branch} in {tree}", prev.title));
                                    }
                                }
                            }
                            if t.move_to(Status::Queued, now()).is_ok() && crate::db::tasks::save_with(conn, &t, Some(&Effect::Start { generation: t.generation })).is_ok() {
                                released.push(t);
                            }
                        }
                        let mine = crate::db::tasks::for_lead(conn, &lead).unwrap_or_default();
                        let all_settled = !mine.is_empty() && mine.iter().all(|t| t.status.settled());
                        let wake = (urgent || all_settled).then(|| (lead.clone(), mine));
                        (released, wake)
                    })
                    .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some((lead, _)) = wake.as_ref() {
                    this.refresh_workers(lead, cx);
                }
                for t in released {
                    let root = this.session_workspace(&t.lead_session, cx);
                    let mode = this
                        .registry
                        .find_runtime(this.active.as_ref(), &t.lead_session, cx)
                        .and_then(|rt| worker_mode(&t, rt.read(cx).mode()))
                        .unwrap_or(aui_protocol::PermissionMode::DenyUnmatched);
                    this.start_worker(t, mode, root, cx);
                }
                if let Some((lead, tasks)) = wake {
                    this.wake_lead(&lead, &tasks, cx);
                }
            });
        })
        .detach();
    }

    /// One message to the lead: each task's state, per criterion.
    pub(super) fn wake_lead(&mut self, lead: &str, tasks: &[Task], cx: &mut Context<Self>) {
        let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), lead, cx) else { return };
        runtime.update(cx, |rt, cx| rt.send_or_queue(wake_text(tasks), cx));
        // docs/90 1.8: the wake carries every ended task's result.
        self.release_ended_workers(tasks, cx);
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
        let Some((runtime, _view)) = self.registry.take(worker) else { return };
        crate::baaz_log!("orchestra: {} ended ({}); releasing worker {worker}", task.id, task.status.as_str());
        runtime.update(cx, |rt, _| rt.shutdown_lane());
        // docs/90 5.5: a released worker sends no more
        // events, so its row stops spinning here.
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
    task.verdict.as_ref().is_none_or(|verdict| {
        verdict.get("criteria").and_then(Value::as_array).is_none_or(|lines| lines.iter().any(|line| line["state"].as_str() == Some("met")))
    })
}

/// The lead's wake-up: its tasks, each with its state and criteria.
pub(crate) fn wake_text(tasks: &[Task]) -> String {
    let mut out = String::from("From Baaz (not the user): your delegated tasks settled.\n");
    for task in tasks {
        // The words the Workers block uses (A-066): "passed" only with a
        // criterion proven met.
        let status = if task.status == Status::Passed && !some_criterion_proven(task) { "finished, not checked" } else { task.status.as_str() };
        out.push_str(&format!("\n- {} ({}, {}): {}", task.title, task.provider, task.role.as_str(), status));
        if let Some(verdict) = &task.verdict {
            if let Some(lines) = verdict.get("criteria").and_then(Value::as_array) {
                for line in lines {
                    out.push_str(&format!("\n    · {} — {} ({})", line["criterion"].as_str().unwrap_or_default(), line["state"].as_str().unwrap_or_default(), line["by"].as_str().unwrap_or_default()));
                }
            }
            if let Some(failures) = verdict.get("failures").and_then(Value::as_array).filter(|f| !f.is_empty()) {
                out.push_str(&format!("\n    failed: {}", failures.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ")));
            }
            if let Some(environment) = verdict.get("environment").and_then(Value::as_str) {
                out.push_str(&format!("\n    not checked: {environment}"));
            }
        }
        if task.report.as_ref().is_some_and(|report| report["taken_from_reply"] == true) {
            out.push_str("\n    it did not call report: its last reply was taken as its report");
        }
    }
    out.push_str("\n\nSummarise for the person per criterion (what is proven, what is not), then land passed work (including work marked finished, not checked) with task_land if they asked for it (never by hand). If they want work that did not pass, task_land asks them on Baaz's card. A reviewer's findings go back to the writer with task_send, not into this folder; never edit a file the person has uncommitted changes in — have the writer change it on its branch and let task_land ask.");
    out
}

/// How a criterion will be proven, from its words: a
/// command or test is the check's, a review the reviewer's, a taste the
/// person's; anything else is not proven.
pub(crate) fn proof_for(text: &str) -> Proof {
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
