//! After a restart: tasks reconciled on open, and the work carried on.
use super::*;

impl Harness {
    /// the reconcile when the app opens — every pending
    /// outbox item is carried out again, a running task whose worker is not
    /// live is resumed from the provider's own files and told to continue,
    /// a waiting task whose links passed meanwhile starts, and task
    /// worktrees left behind are swept ([`sweep_task_worktrees`], docs/90
    /// 5.10). Off the UI thread for the read; never in a capture.
    pub(crate) fn reconcile_tasks_on_open(&mut self, cx: &mut Context<Self>) {
        if crate::runtime::captures() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    with_db(|conn| (crate::db::tasks::load_all(conn).unwrap_or_default(), crate::db::tasks::pending(conn).unwrap_or_default())).unwrap_or_default()
                })
                .await;
            let (tasks, pending) = read;
            // docs/90 5.10: task worktrees earlier runs left locked go.
            let archived_leads: std::collections::HashSet<String> = this
                .update(cx, |this, cx| {
                    let list = this.session_list.read(cx);
                    tasks.iter().map(|t| t.lead_session.clone()).filter(|lead| list.overrides.get(lead).is_some_and(|meta| meta.archived)).collect()
                })
                .unwrap_or_default();
            let swept = tasks.clone();
            cx.background_spawn(async move { sweep_task_worktrees(&crate::store::support_dir(), &swept, &archived_leads) }).detach();
            if tasks.is_empty() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.registry.orchestra.note_offers(&tasks);
                // Every worker's row nests under its lead.
                for task in &tasks {
                    if let Some(worker) = &task.worker_session {
                        let lead = task.lead_session.clone();
                        this.session_list.update(cx, |list, cx| list.set_worker_lead(worker, &lead, cx));
                    }
                }
                let live = |session: &str| this.registry.find_runtime(this.active.as_ref(), session, cx).is_some();
                let actions = core::reconcile(&tasks, &pending, &live);
                crate::baaz_log!("orchestra: reconcile on open: {} task(s), {} action(s)", tasks.len(), actions.len());
                for action in actions {
                    this.carry_out(action, &tasks, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn carry_out(&mut self, action: core::Reconcile, tasks: &[Task], cx: &mut Context<Self>) {
        let find = |id: &str| tasks.iter().find(|t| t.id == id).cloned();
        let lead_mode = |this: &Self, task: &Task, cx: &gpui::App| {
            let parent = this.registry.find_runtime(this.active.as_ref(), &task.lead_session, cx).map(|rt| rt.read(cx).mode()).unwrap_or_default();
            worker_mode(task, parent).unwrap_or(aui_protocol::PermissionMode::DenyUnmatched)
        };
        match action {
            core::Reconcile::Replay(item) => {
                let Some(task) = find(&item.task_id) else { return };
                match item.effect {
                    Effect::Start { generation } if task.status == Status::Queued && task.generation == generation => {
                        let (mode, root) = (lead_mode(self, &task, cx), self.session_workspace(&task.lead_session, cx));
                        self.start_worker(task, mode, root, cx);
                        // Opening is asynchronous. Only its successful database
                        // transition can acknowledge this attempt.
                        return;
                    }
                    Effect::Start { .. } => {}
                    // Done once its judgement is saved, not once it starts:
                    // a check can run for minutes, or wait on a card.
                    Effect::Check if matches!(task.status, Status::Reported | Status::Checking | Status::NeedsYou) => return self.check_task(task, cx),
                    // One sent back to work since is judged when it reports.
                    Effect::Check => {}
                    Effect::WakeLead { lead_session } => {
                        let mine: Vec<Task> = tasks.iter().filter(|t| t.lead_session == lead_session).cloned().collect();
                        self.wake_lead(&lead_session, &mine, cx);
                    }
                    Effect::Send { text } => {
                        if let Some(worker) = task.worker_session.clone() {
                            let _ = self.deliver_from(&task.lead_session, &worker, &text, cx);
                        }
                    }
                    Effect::Stop => {}
                }
                let id = item.id;
                cx.background_spawn(async move {
                    with_db(move |conn| crate::db::tasks::mark_done(conn, id).ok());
                })
                .detach();
            }
            core::Reconcile::Resume { task_id } => {
                let Some(mut task) = find(&task_id) else { return };
                let Some(worker) = task.worker_session.clone() else { return };
                let mode = lead_mode(self, &task, cx);
                // Its row was last touched when its worker was last heard.
                let heard = self.session_list.read(cx).sessions.iter().find(|row| row.id == worker).map_or(0, |row| row.updated.timestamp_millis());
                task.resumed(heard, now());
                let id = task.id.clone();
                cx.background_spawn(async move {
                    with_db(move |conn| {
                        let Some(mut task) = crate::db::tasks::load(conn, &id).ok().flatten().filter(|task| task.status == Status::Running) else { return };
                        task.resumed(heard, now());
                        save_task(conn, &task);
                    })
                })
                .detach();
                self.run_on_main(cx, move |this, window, cx| {
                    this.reopen_worker(&worker, mode, move |this, resumed, cx| match resumed {
                        Ok(session) => {
                            this.registry.orchestra.workers.insert(session.clone(), task.id.clone());
                            this.terminal_service.page_tools.set_worker_lead(&session, Some(&task.lead_session));
                            if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &session, cx) {
                                runtime.update(cx, |rt, cx| rt.send_or_queue(CONTINUE_TEXT.to_owned(), cx));
                            }
                        }
                        Err(why) => {
                            crate::baaz_log!("orchestra: {} could not resume ({why}); it needs the person", task.id);
                            let mut task = task;
                            let _ = task.move_to(Status::NeedsYou, now());
                            task.verdict = Some(json!({"needs_you": format!("the worker could not resume after a restart: {why}")}));
                            // What it committed before the restart is judged.
                            let row = task.clone();
                            cx.spawn(async move |this, cx| {
                                cx.background_spawn(async move {
                                    with_db(move |conn| save_task(conn, &row));
                                })
                                .await;
                                let _ = this.update(cx, |this, cx| this.settle_stop(task, cx));
                            })
                            .detach();
                        }
                    }, window, cx);
                });
            }
            core::Reconcile::Release { task_id } => {
                let Some(mut task) = find(&task_id) else { return };
                if task.move_to(Status::Queued, now()).is_err() {
                    return;
                }
                let (mode, root) = (lead_mode(self, &task, cx), self.session_workspace(&task.lead_session, cx));
                // The queued attempt and its outbox row must exist before
                // even an inline open can finish.
                cx.spawn(async move |this, cx| {
                    let queued = cx.background_spawn(async move {
                        with_db(move |conn| {
                            let current = crate::db::tasks::load(conn, &task.id).ok().flatten()?;
                            if current.status != Status::Waiting || current.generation != task.generation {
                                return None;
                            }
                            crate::db::tasks::save_with(conn, &task, Some(&Effect::Start { generation: task.generation })).ok()?;
                            Some(task)
                        }).flatten()
                    }).await;
                    if let Some(queued) = queued {
                        let _ = this.update(cx, |this, cx| this.start_worker(queued, mode, root, cx));
                    }
                })
                .detach();
            }
        }
    }
}

/// What a resumed worker is told after a restart:
/// never the original prompt again. A goal on a provider that holds it
/// natively gets its goal set again instead (docs/90 3.10).
pub(crate) const CONTINUE_TEXT: &str = "From Baaz (not the user): Baaz restarted while you were working. Continue from where you stopped.";
