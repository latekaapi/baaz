//! The quiet-worker rules: the stall tick, its nudge, and a worker that stopped without reporting.
use super::*;

/// How long a wake may take to start a turn before it counts as refused.
const REFUSED_WAIT_MS: i64 = 60_000;
/// How long after a wake's turn failed, or it was refused a second time, it
/// is sent again.
const FAILED_WAIT_MS: i64 = 15 * 60_000;

impl Harness {
    /// At `now` (ms), tell workers (and their lead) as their task's budget
    /// runs down, give one that spent it a few minutes to finish up, then
    /// stop it ([`core::budget_step`]), all before any prod. Otherwise nudge after 10 quiet minutes, interrupt and resend the
    /// nudge after 5 more, then the task needs the person and its lead is
    /// woken. docs/90 2.7: a worker with no turn in flight has ended its
    /// turn without `report` — it is prodded at once, and after it answers
    /// and stops again its last reply is its report ([`core::idle_step`],
    /// [`settle_unreported`]). Run once a minute while the window lives.
    pub(crate) fn stall_tick(&mut self, now: i64, cx: &mut Context<Self>) {
        // A wake whose lead's turn ended in a way nothing said, one that was
        // refused (a billing question, a missing folder), and one whose turn
        // failed a while ago.
        let due = self.registry.orchestra.waking.iter().filter(|(_, wake)| match wake {
            Waking::Due => true,
            Waking::Sent { at, tries, .. } => now - at >= if *tries == 0 { REFUSED_WAIT_MS } else { FAILED_WAIT_MS },
            Waking::Failed { at, .. } => now - at >= FAILED_WAIT_MS,
            Waking::Stopped | Waking::Writing { .. } => false,
        });
        for lead in due.map(|(lead, _)| lead.clone()).collect::<Vec<_>>() {
            if !self.worker_in_turn(&lead, cx) {
                self.wake_lead(&lead, cx);
            }
        }
        let workers: Vec<(String, String)> = self.registry.orchestra.workers.iter().map(|(w, t)| (w.clone(), t.clone())).collect();
        if workers.is_empty() {
            return;
        }
        let heard: Vec<(String, i64, Option<String>, Option<Ended>)> = workers
            .iter()
            .filter_map(|(w, _)| {
                let rt = self.registry.find_runtime(self.active.as_ref(), w, cx)?;
                let rt = rt.read(cx);
                let said = rt.last_assistant_text();
                // `Some` when no turn is in flight: the turn ended.
                let idle = (!rt.turn.busy()).then(|| Ended {
                    reply: said.clone(),
                    failed: self.session_list.read(cx).overrides.get(w).and_then(|meta| meta.last_error.clone()),
                });
                Some((w.clone(), rt.last_event_ms, said, idle))
            })
            .collect();
        cx.spawn(async move |this, cx| {
            let steps = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut out = Vec::new();
                        for (worker, last, said, idle) in heard {
                            let Some(mut task) = crate::db::tasks::for_worker(conn, &worker).ok().flatten() else { continue };
                            if task.status != Status::Running || task.watched {
                                continue;
                            }
                            let budget = core::budget_step(&task, now, idle.as_ref().map(|_| last));
                            let told = match &budget {
                                core::BudgetStep::Within | core::BudgetStep::Stop(_) => None,
                                core::BudgetStep::Finishing => continue,
                                core::BudgetStep::Warn(percent) => {
                                    task.warned = *percent;
                                    Some(Tick::Warned(*percent))
                                }
                                core::BudgetStep::Grace(_) => {
                                    task.grace = Some(now);
                                    // Its answer to this is not a turn that
                                    // ended unreported again.
                                    (task.stall, task.prodded) = (None, None);
                                    Some(Tick::SpentBudget)
                                }
                            };
                            if let Some(tick) = told {
                                let _ = crate::db::tasks::save(conn, &task);
                                out.push((worker, tick, task));
                                continue;
                            }
                            if let core::BudgetStep::Stop(reason) = budget {
                                task.stall = None;
                                let _ = task.move_to(Status::NeedsYou, now);
                                task.verdict = Some(json!({"needs_you": reason}));
                                take_last_words(&mut task, said);
                                save_stopped(conn, &task);
                                out.push((worker, Tick::OverBudget, task));
                                continue;
                            }
                            let step = match idle {
                                Some(ended) => match core::idle_step(task.prodded, last) {
                                    core::IdleStep::Wait => continue,
                                    core::IdleStep::Prod => {
                                        task.prodded = Some(now);
                                        Tick::Prod
                                    }
                                    core::IdleStep::Settle => {
                                        task = settle_unreported(task, ended, now);
                                        Tick::Settle
                                    }
                                },
                                None => {
                                    let step = core::stall_step(now, last, task.stall);
                                    match step {
                                        core::StallStep::Wait => continue,
                                        core::StallStep::Reset => task.stall = None,
                                        core::StallStep::Nudge => task.stall = Some((1, now)),
                                        core::StallStep::Interrupt => task.stall = Some((2, now)),
                                        core::StallStep::NeedsYou => {
                                            task.stall = None;
                                            let _ = task.move_to(Status::NeedsYou, now);
                                            task.verdict = Some(json!({"needs_you": "the worker went quiet: nudged, then interrupted, and still nothing"}));
                                            take_last_words(&mut task, said);
                                        }
                                    }
                                    Tick::Stall(step)
                                }
                            };
                            // Judged next, also after a restart.
                            let effect = matches!(task.status, Status::Reported | Status::NeedsYou).then_some(Effect::Check);
                            let _ = crate::db::tasks::save_with(conn, &task, effect.as_ref());
                            out.push((worker, step, task));
                        }
                        out
                    })
                    .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let leads: std::collections::HashSet<String> = steps.iter().map(|(_, _, t)| t.lead_session.clone()).collect();
                for lead in leads {
                    this.refresh_workers(&lead, cx);
                }
                for (worker, step, task) in steps {
                    let runtime = this.registry.find_runtime(this.active.as_ref(), &worker, cx);
                    match (step, runtime) {
                        (Tick::OverBudget, runtime) => {
                            this.withdraw_task_cards(&task, cx);
                            if let Some(rt) = runtime {
                                rt.update(cx, |rt, cx| rt.interrupt(cx));
                            }
                            this.settle_stop(task, cx);
                        }
                        (Tick::Warned(percent), runtime) => {
                            if let Some(rt) = runtime {
                                super::messages::steer_or_send(&rt, core::warning_text(&task, percent, now), cx);
                            }
                            let words = format!(
                                "\"{}\" ({}) has used {percent}% of its budget ({}). It was told to commit as it goes. Nothing is needed from you, unless it should have more: {} with amend.budget.",
                                task.title, task.id, core::budget_words(&task, now), mcp_bridge::names::TASK_SEND
                            );
                            this.tell_lead(&task.lead_session, words, cx);
                        }
                        (Tick::SpentBudget, Some(rt)) => {
                            let reason = core::over_budget(&task, now).unwrap_or_default();
                            crate::baaz_log!("orchestra: {} {reason}; it has a few minutes to finish up", task.id);
                            super::messages::steer_or_send(&rt, core::grace_text(&reason), cx);
                        }
                        (Tick::Prod, Some(rt)) => rt.update(cx, |rt, cx| rt.send_or_queue(core::UNREPORTED_TEXT.to_owned(), cx)),
                        (Tick::Settle, _) if task.status == Status::Reported => {
                            crate::baaz_log!("orchestra: {} stopped without report twice; its last reply is its report", task.id);
                            this.check_task(task, cx);
                        }
                        (Tick::Settle, _) if task.status == Status::NeedsYou => this.settle_stop(task, cx),
                        (Tick::Settle, _) => {
                            crate::baaz_log!("orchestra: {} stopped without reporting (no commit)", task.id);
                            this.task_settled(task, cx);
                        }
                        (Tick::Stall(core::StallStep::Nudge), Some(rt)) => rt.update(cx, |rt, cx| rt.send_or_queue(NUDGE_TEXT.to_owned(), cx)),
                        (Tick::Stall(core::StallStep::Interrupt), Some(rt)) => rt.update(cx, |rt, cx| {
                            rt.interrupt(cx);
                            rt.send_or_queue(NUDGE_TEXT.to_owned(), cx);
                        }),
                        (Tick::Stall(core::StallStep::NeedsYou), _) => this.settle_stop(task, cx),
                        _ => {}
                    }
                }
            });
        })
        .detach();
    }
}

/// Save a task Baaz stopped, with its work still to be judged: the outbox
/// keeps that through a restart ([`Harness::settle_stop`]). A save that
/// fails is put back by [`save_task`] as any other is.
fn save_stopped(conn: &mut crate::db::Connection, task: &Task) {
    if crate::db::tasks::save_with(conn, task, Some(&Effect::Check)).is_err() {
        save_task(conn, task);
    }
}

/// Plan 101 F8: a reviewer or helper stopped before it reported has nothing
/// but its last reply (`said`): that is its report, as
/// [`settle_unreported`] takes an idle one's.
fn take_last_words(task: &mut Task, said: Option<String>) {
    if let Some(said) = said.filter(|said| !task.role.writes() && task.report.is_none() && !said.trim().is_empty()) {
        task.report = Some(json!({"result": said, "criteria": [], "taken_from_reply": true}));
    }
}

/// docs/90 2.7: a task Baaz stopped because its worker stopped without
/// reporting (and, a writer, made no commit).
pub(crate) fn stopped_without_reporting(task: &Task) -> bool {
    task.status == Status::Stopped && task.verdict.as_ref().is_some_and(|verdict| verdict["stopped_without_reporting"] == true)
}

/// The nudge a quiet worker gets.
pub(crate) const NUDGE_TEXT: &str = "From Baaz (not the user): you have been quiet for a while. If your task is done, commit and call report; if you are blocked, call escalate; otherwise carry on.";

/// What one [`Harness::stall_tick`] did for one worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tick {
    /// This much of its budget, in percent, is used: worker and lead hear it.
    Warned(u8),
    /// The task reached its ceiling: its worker is told to finish up.
    SpentBudget,
    /// It had its time to finish up. Interrupt any active turn and wake its lead.
    OverBudget,
    /// Its turn ended with no report: prodded (docs/90 2.7).
    Prod,
    /// It ended again after the prod: its reply is its report, or it stopped.
    Settle,
    /// The quiet rules for a turn still in flight.
    Stall(core::StallStep),
}
