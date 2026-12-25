//! The Workers block and pane: who waits and who is live, the rows they draw, a worker beside the lead, its cards and reopening it for a fix.
use super::*;

impl Harness {
    /// the Workers block's ↗ — the worker opens beside its
    /// lead in the right pane (its own view and composer); the person stays
    /// on the lead. A folded chain's row names its last step (5.5, 5.13),
    /// so that is the one that opens.
    ///
    /// docs/90 5.17: a finished worker's runtime was released
    /// ([`Self::release_ended_workers`]), so it is reopened from its record
    /// first — resumed in the background as the sidebar reopens a finished
    /// session, in the mode its task gave it — and opens beside once it
    /// lands. Nothing to reopen (no record) says so in a toast.
    pub(crate) fn open_worker_beside(&mut self, worker: &str, cx: &mut Context<Self>) {
        if self.registry.parked(worker).is_some() {
            self.show_worker_beside(worker, cx);
            return;
        }
        if !self.session_list.read(cx).provider_sessions.contains_key(worker) {
            crate::baaz_log!("orchestra: worker {worker} has no record; nothing to open beside");
            self.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't open the worker", "Baaz has no record of its session.", cx));
            return;
        }
        crate::baaz_log!("orchestra: worker {worker} is not live; reopening it to open beside");
        // The ↗ is on the lead's Workers block: the lead is the open session.
        let (lead, parent) = self
            .active
            .as_ref()
            .map(|lead| (lead.read(cx).rt(cx).session_id.clone(), lead.read(cx).rt(cx).mode()))
            .unwrap_or_default();
        let key = worker.to_owned();
        let worker = worker.to_owned();
        cx.spawn(async move |this, cx| {
            let task = cx
                .background_spawn(async move {
                    with_db(move |conn| crate::db::tasks::for_lead(conn, &lead).unwrap_or_default())
                        .unwrap_or_default()
                        .into_iter()
                        .find(|task| task.worker_session.as_deref() == Some(key.as_str()))
                })
                .await;
            let mode = task.map_or(parent, |task| worker_mode(&task, parent).unwrap_or(aui_protocol::PermissionMode::DenyUnmatched));
            let _ = this.update(cx, |this, cx| {
                this.run_on_main(cx, move |this, window, cx| {
                    this.reopen_worker(&worker, mode, |this, reopened, cx| match reopened {
                        Ok(id) => {
                            if let Some(provider) = this.registry.parked(&id).map(|view| view.read(cx).rt(cx).provider_kind()) {
                                // A provider that pages its history (Muse)
                                // resumes without it: it pages in now.
                                if provider.has(provider::ProviderTrait::PagesHistory) {
                                    if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &id, cx) {
                                        runtime.update(cx, |rt, cx| rt.backfill_lane(cx));
                                    }
                                }
                            }
                            this.show_worker_beside(&id, cx);
                        }
                        Err(why) => {
                            crate::baaz_log!("orchestra: a finished worker did not reopen ({why})");
                            this.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't open the worker", why, cx));
                        }
                    }, window, cx);
                });
            });
        })
        .detach();
    }

    /// [`Self::open_worker_beside`] for a worker whose view is live.
    pub(super) fn show_worker_beside(&mut self, worker: &str, cx: &mut Context<Self>) {
        let Some(view) = self.registry.parked(worker) else { return };
        // The task's title, from the lead's Workers block; else the row's.
        let from_block = self
            .active
            .as_ref()
            .and_then(|lead| lead.read(cx).rt(cx).delegation.workers.iter().find(|row| row.id.as_ref() == worker).map(|row| row.title.to_string()));
        let title = from_block
            .or_else(|| self.session_list.read(cx).sessions.iter().find(|row| row.id == worker).map(|row| row.label.clone()))
            .unwrap_or_else(|| "Worker".into());
        self.right_pane.update(cx, |pane, _| pane.worker = Some((view, title)));
        let kind = crate::layout::right_kind(crate::layout::Layout::get(cx));
        self.open_right_on(kind, cx);
        // The pane draws the worker on its next refresh.
        self.refresh_right_now(cx);
    }

    /// push a lead's Workers block (and, once its tasks
    /// settle, their per-criterion summary) from its task rows.
    pub(crate) fn refresh_workers(&mut self, lead: &str, cx: &mut Context<Self>) {
        // A worker's worktree went on this path: say any teardown that did not run cleanly.
        self.say_teardown_notes(cx);
        let lead = lead.to_owned();
        cx.spawn(async move |this, cx| {
            let key = lead.clone();
            // The tasks, what their workers (past ones too) spent, and the
            // task this session works on itself, when it is a worker.
            let (tasks, spent, own) = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let tasks = crate::db::tasks::for_lead(conn, &key).unwrap_or_default();
                        let spent = baaz_core::db::usage_daily::worker_totals(conn, &tasks).ok();
                        (tasks, spent, crate::db::tasks::for_worker(conn, &key).ok().flatten())
                    })
                    .unwrap_or_default()
                })
                .await;
            let (tasks, unsaved) = with_unsaved(tasks);
            let _ = this.update(cx, |this, cx| {
                this.registry.orchestra.note_offers(&tasks);
                this.stop_served(&lead, &tasks, cx);
                this.session_list.update(cx, |list, cx| list.set_task_marks(&lead, task_marks(&tasks), cx));
                for task in tasks.iter().chain(&own) {
                    this.show_own_task(task, cx);
                }
                let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &lead, cx) else { return };
                let waiting = this.workers_waiting(&tasks, cx);
                let live = this.workers_live(&tasks, cx);
                let (mut rows, summary) = workers_view(&tasks, now(), &waiting, &live);
                mark_unsaved(&mut rows, &tasks, &unsaved);
                runtime.update(cx, |rt, cx| {
                    rt.set_workers(rows, summary, cx);
                    rt.set_workers_cost(spent.as_ref().and_then(cost_words), cx);
                });
            });
        })
        .detach();
    }

    /// Put `task` on its worker's own screen, when that is open: what it was
    /// asked, what decides whether it passes, and its lead (101b item 7).
    fn show_own_task(&mut self, task: &Task, cx: &mut Context<Self>) {
        let Some(runtime) = task.worker_session.as_deref().and_then(|worker| self.registry.find_runtime(self.active.as_ref(), worker, cx)) else { return };
        let list = self.session_list.read(cx);
        let lead = list.sessions.iter().find(|row| row.id == task.lead_session).map_or_else(|| "its lead".to_owned(), |row| format!("\u{201c}{}\u{201d}", row.label));
        let own = own_task(task, lead, now());
        runtime.update(cx, |rt, cx| rt.set_own_task(task.lead_session.clone(), own, cx));
    }

    /// docs/90 1.6: what each running task's worker is
    /// waiting on the person for, read from the worker's own runtime (its
    /// pending card or tap, [`crate::session::SessionRuntime::row_pending`]):
    /// worker session id → the approval's headline. No state of its own.
    pub(crate) fn workers_waiting(&self, tasks: &[Task], cx: &gpui::App) -> HashMap<String, String> {
        tasks
            .iter()
            .filter(|task| task.status == Status::Running)
            .filter_map(|task| {
                let worker = task.worker_session.as_ref()?;
                let runtime = self.registry.find_runtime(self.active.as_ref(), worker, cx)?;
                let (approval, question) = runtime.read(cx).row_pending();
                Some((worker.clone(), approval.or(question)?))
            })
            .collect()
    }

    /// docs/90 5.5: each running task's worker as its runtime is now —
    /// starting (no output yet), working or idle — by worker session id.
    /// No state of its own.
    pub(crate) fn workers_live(&self, tasks: &[Task], cx: &gpui::App) -> HashMap<String, WorkerLive> {
        tasks
            .iter()
            .filter(|task| task.status == Status::Running)
            .filter_map(|task| {
                let worker = task.worker_session.as_ref()?;
                let runtime = self.registry.find_runtime(self.active.as_ref(), worker, cx)?;
                Some((worker.clone(), worker_live(runtime.read(cx))))
            })
            .collect()
    }

    /// docs/90 5.5: every lead whose Workers block has a row
    /// still going re-reads it, so each row's minutes count from its
    /// worker's start. Run from the minute tick.
    pub(crate) fn refresh_live_workers(&mut self, cx: &mut Context<Self>) {
        let leads: Vec<String> = self
            .registry
            .runtimes(self.active.as_ref(), cx)
            .into_iter()
            .map(|rt| rt.read(cx))
            .filter(|rt| rt.delegation.workers.iter().any(|row| !row.state.settled()))
            .map(|rt| rt.session_id.clone())
            .collect();
        for lead in leads {
            self.refresh_workers(&lead, cx);
        }
    }

    /// docs/90 5.5: the person pressed Stop in a worker: its task
    /// stops exactly as `task_stop` stops it (the same transition and
    /// `Effect::Stop`), its waiting cards are withdrawn from its lead and
    /// itself, and the lead is settled ([`Self::task_settled`]). A session
    /// that is no task's worker, or whose task already ended, is left.
    pub(crate) fn worker_stopped_by_person(&mut self, worker: &str, cx: &mut Context<Self>) {
        if !self.registry.orchestra.workers.contains_key(worker) {
            return;
        }
        let worker = worker.to_owned();
        cx.spawn(async move |this, cx| {
            let stopped = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut task = crate::db::tasks::for_worker(conn, &worker).ok().flatten()?;
                        // A task that needs the person stops too; one that
                        // passed, failed, stopped or landed is over.
                        if matches!(task.status, Status::Passed | Status::Failed | Status::Stopped | Status::Landed) || task.move_to(Status::Stopped, now()).is_err() {
                            return None;
                        }
                        crate::db::tasks::save_with(conn, &task, Some(&Effect::Stop)).ok()?;
                        Some(task)
                    })
                    .flatten()
                })
                .await;
            let Some(task) = stopped else { return };
            let _ = this.update(cx, |this, cx| {
                crate::baaz_log!("orchestra: {} stopped by the person in its worker", task.id);
                this.withdraw_task_cards(&task, cx);
                this.refresh_workers(&task.lead_session, cx);
                this.task_settled(task, cx);
            });
        })
        .detach();
    }

    /// docs/90 5.5 (P2-11): a stopped task's pending cards settle as not
    /// needed — its escalation cards in its lead and its worker, and the
    /// worker's parked approvals (the Needs you of docs/90 1.6), which
    /// re-read its lead's Workers row and its own sidebar row as they go.
    /// Run before the worker is interrupted or released.
    pub(super) fn withdraw_task_cards(&mut self, task: &Task, cx: &mut Context<Self>) {
        for session in [Some(task.lead_session.clone()), task.worker_session.clone()].into_iter().flatten() {
            if let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), &session, cx) {
                runtime.update(cx, |rt, cx| rt.withdraw_escalations_of(&task.id, "Not needed: the task was stopped.", cx));
            }
        }
        if let Some(runtime) = task.worker_session.as_deref().and_then(|worker| self.registry.find_runtime(self.active.as_ref(), worker, cx)) {
            runtime.update(cx, |rt, cx| rt.withdraw_taps_of_stopped_task(cx));
        }
    }

    /// The question on `card` was answered elsewhere, as `said` tells: the
    /// card settles in the lead's transcript and the worker's.
    pub(super) fn settle_question_cards(&mut self, task: &Task, card: &str, said: &str, cx: &mut Context<Self>) {
        for session in [Some(task.lead_session.clone()), task.worker_session.clone()].into_iter().flatten() {
            if let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), &session, cx) {
                if runtime.update(cx, |rt, cx| rt.withdraw_escalations_of(&task.id, said, cx)) > 0 {
                    crate::baaz_log!("orchestra: {card} settled in {session}: answered elsewhere");
                }
            }
            self.sync_row_live(&session, false, cx);
        }
    }

    /// The tasks a land (or a merge by hand) closed, as `answer` lists them,
    /// ask nothing any more: their question cards settle wherever they are.
    pub(super) fn settle_closed_questions(&mut self, answer: &Value, cx: &mut Context<Self>) {
        let closed = |row: &&Value| ["landed", "landed_with", "already_merged"].iter().any(|key| !row[*key].is_null()) || row["status"] == Status::Landed.as_str();
        let rows = [&answer["steps"], &answer["closed_with_it"]].into_iter().filter_map(Value::as_array).flatten().chain([answer]);
        let ids: Vec<String> = rows.filter(closed).filter_map(|row| row["task"].as_str()).map(str::to_owned).collect();
        for runtime in self.registry.runtimes(self.active.as_ref(), cx) {
            let settled = runtime.update(cx, |rt, cx| ids.iter().map(|id| rt.withdraw_escalations_of(id, "Its work is in the project already.", cx)).sum::<usize>());
            if settled > 0 {
                let session = runtime.read(cx).session_id.clone();
                self.sync_row_live(&session, false, cx);
            }
        }
    }

    /// docs/90 1.6: a worker's approvals moved — its lead's Workers row
    /// re-reads them; and (docs/95 8.2) a worker's finished turn reached
    /// the ledger — the block's spend re-reads. The lead is the one whose
    /// block lists the worker.
    pub(crate) fn worker_attention_changed(&mut self, worker: &str, cx: &mut Context<Self>) {
        if !self.registry.orchestra.workers.contains_key(worker) {
            return;
        }
        let lead = self
            .registry
            .runtimes(self.active.as_ref(), cx)
            .into_iter()
            .find(|rt| rt.read(cx).delegation.workers.iter().any(|row| row.id.as_ref() == worker))
            .map(|rt| rt.read(cx).session_id.clone());
        if let Some(lead) = lead {
            self.refresh_workers(&lead, cx);
        }
    }

    /// a worker whose task settled was sent a new message by
    /// the person — a comment on its diff becomes a fix: the task runs
    /// again (its fix-up count and verdict start over), and Baaz checks it
    /// again when it reports. A running task is left as it is, and so is
    /// one that waits on an answer when another session wrote (`peer`):
    /// that is not the answer.
    pub(crate) fn reopen_for_fix(&mut self, worker: &str, peer: bool, cx: &mut Context<Self>) {
        let worker = worker.to_owned();
        cx.spawn(async move |this, cx| {
            let reopened = cx
                .background_spawn(async move {
                    start::reads_again(&worker);
                    with_db(move |conn| {
                        let mut task = crate::db::tasks::for_worker(conn, &worker).ok().flatten()?;
                        if !matches!(task.status, Status::Passed | Status::Failed | Status::NeedsYou) || (peer && task.question.is_some()) {
                            return None;
                        }
                        let question = task.question.clone();
                        task.run_again(now()).ok()?;
                        task.fixups = 0;
                        task.verdict = None;
                        task.drop_report();
                        // A failed save still goes on: the person's answer
                        // or the fix-up reaches the worker, and the block
                        // says the status was not saved (N-02).
                        save_task(conn, &task);
                        Some((task, question))
                    })
                    .flatten()
                })
                .await;
            if let Some((task, question)) = reopened {
                crate::baaz_log!("orchestra: {} reopened for a fix", task.id);
                let _ = this.update(cx, |this, cx| {
                    // One opened by hand after a restart was not watched.
                    this.reach_worker(&task, |_, _, _| {}, cx);
                    this.serve_again(&task, cx);
                    this.refresh_workers(&task.lead_session, cx);
                    if let Some(question) = question {
                        this.settle_question_cards(&task, &question.card, "Answered in the worker's own chat.", cx);
                        this.tell_lead(&task.lead_session, format!("\"{}\" ({}) asked \"{}\", and it was answered in the worker's own chat. Nothing is needed from you.", task.title, task.id, question.text), cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Show a lead and local worker rows, including the summary for
    /// settled or unchecked work. Nothing runs and no task row is written.
    #[cfg(feature = "probe")]
    pub(crate) fn step_workers_fixture(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        // `needs-you` (docs/90 1.6): the running fixture with the reviewer
        // waiting on an approval, as its runtime would report it.
        // `settled-folded`: the settled fixture with its summary folded to
        // the header line, as its header's click leaves it.
        let unchecked = rest.trim() == "unchecked";
        let folded = rest.trim() == "settled-folded";
        // `stopped` (plan 101 F8): the running fixture with its writer
        // stopped by its budget, its commits judged.
        let stopped = rest.trim() == "stopped";
        // `question` (plan 101 F6): the running fixture with the reviewer's
        // question to the person on its card in the lead.
        let question = rest.trim() == "question";
        // `review-hold` (plan 101 V1): a finished writer its reviewer holds.
        let held = rest.trim() == "review-hold";
        // `many` (plan 101 F12, 101b item 3): twenty-four workers in mixed
        // states, no chain: the lead of the owner's M3.5 run.
        let many = rest.trim() == "many";
        // `screens` (plan 101 V4): a finished writer whose screens Baaz
        // captured, one of which its reviewer never opened.
        let screens = rest.trim() == "screens";
        let (settled, asking) = match rest.trim() {
            "" | "running" | "question" | "many" => (false, false),
            "settled" | "settled-folded" | "unchecked" | "review-hold" | "screens" => (true, false),
            "needs-you" | "cost" | "stopped" => (false, rest.trim() == "needs-you"),
            other => return Err(format!("workers-fixture: `{other}` is not running, settled, settled-folded, unchecked, needs-you, question, cost, stopped, review-hold, screens or many")),
        };
        // `cost` (docs/95 8.2): the running fixture with what its workers
        // spent, as the ledger would add it up — nothing is read or written.
        let spent = (rest.trim() == "cost").then(|| baaz_core::db::usage_daily::Totals {
            key: String::new(), turns: 9, tokens_in: 1_150_000, tokens_out: 84_000, cache_read: 0, cost_usd: 3.4, estimate_usd: 0.0, unpriced_turns: 0, missing_costs: 0,
        });
        let lead_view = self.active.clone().ok_or("no open session to lead")?;
        let lead = lead_view.read(cx).rt(cx).session_id.clone();
        let project = self.session_list.read(cx).sessions.iter().find(|row| row.id == lead).and_then(|row| row.project.clone());
        let workspace = self.current_project(cx).map(|p| p.root.to_string_lossy().into_owned());
        let now = baaz_core::clock::now_local();
        let workers: &[(&str, &str)] = if unchecked {
            &[("fixture-worker-review", "Review coverage")]
        } else {
            &[("fixture-worker-write", "Write 15 questions"), ("fixture-worker-review", "Review them"), ("fixture-worker-import", "Import the approved ones")]
        };
        let at = baaz_core::clock::now_ms() as i64;
        let task = |id: &str, title: &str, provider: &str, role: Role, status: Status, minutes: i64, verdict: Option<Value>| {
            let mut t = baaz_core::tasks::Task {
                id: format!("task-{id}"),
                lead_session: lead.clone(),
                worker_session: Some(id.to_owned()),
                provider: provider.to_owned(),
                role,
                status,
                title: title.to_owned(),
                verdict,
                created_at: at,
                updated_at: at,
                started_at: (status != Status::Waiting).then_some(at - minutes * 60_000),
                ..baaz_core::tasks::Task::blank()
            };
            t.updated_at = at;
            t
        };
        let line = |c: &str, state: &str, by: &str| json!({"criterion": c, "state": state, "by": by});
        let tasks = if screens {
            use baaz_core::walks::{verdict, Manifest, Opened, Shot};
            let shot = |id: &str, name: &str, width: u32, problem: Option<&str>| Shot { id: id.into(), name: name.into(), width, problem: problem.map(str::to_owned), ..Shot::default() };
            let shots = vec![shot("trip-sheet-1280", "Trip sheet", 1280, None), shot("trip-sheet-390", "Trip sheet", 390, None), shot("menu-390", "Menu", 390, Some("no control is named \"Open menu\""))];
            let seen = Manifest { commit: Some("tip".into()), shots, ..Manifest::default() };
            let review = task(workers[1].0, workers[1].1, "codex", Role::Reviewer, Status::Passed, 9, Some(json!({"by": "the report", "criteria": []})));
            let opened = vec![Opened { task: format!("task-{}", workers[0].0), shot: "trip-sheet-1280".into(), commit: Some("tip".into()) }];
            vec![
                task(workers[0].0, workers[0].1, "claude-code", Role::Writer, Status::Passed, 42, Some(json!({"passed": true, "tip": "tip", "screens": verdict(&seen, None), "criteria": [
                    line("The tests pass", "met", "the check, `npm test` exits 0"),
                    line("No box inside a box on the trip sheet", "met", "the reviewer (Review them)"),
                ]}))),
                Task { report: Some(json!({"result": "Calm", "outcome": "accept"})), opened, ..review },
            ]
        } else if held {
            // Plan 101 V1: Acme's review of Phase C, by its outcome.
            let by = |finding: &str| format!("the reviewer (Review them): {finding}");
            let findings = json!([
                {"severity": "P0", "criterion": "2", "where": "/packs hero", "evidence": "two filled primary buttons"},
                {"severity": "P0", "criterion": "3", "where": "/packs/fractions at 390", "evidence": "a box inside a box"},
                {"severity": "P1", "criterion": "", "where": "/packs at 390", "evidence": "\"Mathematics\" breaks across two lines"},
            ]);
            let mut review = task(workers[1].0, workers[1].1, "codex", Role::Reviewer, Status::Passed, 12, Some(json!({"by": "the report", "criteria": []})));
            review.report = Some(json!({"result": "Hold", "outcome": "hold", "findings": findings}));
            vec![
                task(workers[0].0, workers[0].1, "claude-code", Role::Writer, Status::Passed, 42, Some(json!({"passed": true, "criteria": [
                    line("The tests pass", "met", "the check, `npm test` exits 0"),
                    line("One primary button per screen", "not met", &by("P0 · /packs hero: two filled primary buttons")),
                    line("No box inside a box", "not met", &by("P0 · /packs/fractions at 390: a box inside a box")),
                ]}))),
                review,
            ]
        } else if many {
            let titles = [
                "Audit the shop pages", "Draft the Tamil captions", "Check the captions", "Import the packs", "Render three widths", "Review the renders", "Fix the pack hero",
                "Write the price tests", "Sweep for dead links", "Compress the pictures", "Review the price copy", "Check the sitemap", "Move the old packs", "Write the release note",
                "Draft the parent letter", "Check the letter", "Rename the pack slugs", "Test the redirects", "Audit the fonts", "Review the footers", "Fix the print sheet",
                "Seed the demo packs", "Check the demo packs", "Close the old tickets",
            ];
            let states = [Status::Passed, Status::Running, Status::Passed, Status::Running, Status::NeedsYou, Status::Waiting, Status::Stopped];
            (titles.iter().zip(states.iter().cycle()).enumerate())
                .map(|(n, (title, status))| {
                    let (provider, role) = [("claude-code", Role::Writer), ("codex", Role::Reviewer), ("muse", Role::Writer)][n % 3];
                    task(&format!("fixture-worker-{n}"), title, provider, role, *status, 7 * n as i64 + 2, None)
                })
                .collect()
        } else if unchecked {
            let criteria = ["List uncovered paths", "Check empty input", "Review error handling", "Report missing tests"]
                .map(|text| line(text, "not proven", "no check ran"));
            vec![task(workers[0].0, workers[0].1, "codex", Role::Reviewer, Status::Passed, 3, Some(json!({"criteria": criteria})))]
        } else if settled {
            vec![
                task("fixture-worker-write", "Write 15 questions", "claude-code", Role::Writer, Status::Passed, 6, Some(json!({"criteria": [line("15 questions on fractions", "not proven", "nothing checks it"), line("The tests pass", "met", "the check")]}))),
                baaz_core::tasks::Task { report: Some(json!({"outcome": "accept"})), ..task("fixture-worker-review", "Review them", "codex", Role::Reviewer, Status::Passed, 3, Some(json!({"criteria": [line("Each question reviewed as correct", "met", "the reviewer")]}))) },
                task("fixture-worker-import", "Import the approved ones", "muse", Role::Writer, Status::Passed, 1, Some(json!({"criteria": [line("14 rows in the questions table", "met", "the check"), line("The wording suits Quiz", "for you to judge", "you")]}))),
            ]
        } else if stopped {
            let judged = json!({"passed": true, "commits": 3, "check": "`npm test` exits 0", "criteria": [line("Three widths render", "not proven", "nothing checks it"), line("The tests pass", "met", "the check")]});
            vec![
                task("fixture-worker-write", "Write 15 questions", "claude-code", Role::Writer, Status::NeedsYou, 42, Some(json!({"needs_you": "spent 2.1M of 2M tokens", "judged": judged, "preserved": {"ref": "refs/baaz/preserved/fixture", "files": ["shots.mjs"]}}))),
                task("fixture-worker-review", "Review them", "codex", Role::Reviewer, Status::Waiting, 0, None),
                task("fixture-worker-import", "Import the approved ones", "muse", Role::Writer, Status::Waiting, 0, None),
            ]
        } else {
            let review = if asking { Status::Running } else { Status::NeedsYou };
            vec![
                task("fixture-worker-write", "Write 15 questions", "claude-code", Role::Writer, Status::Passed, 6, None),
                task("fixture-worker-review", "Review them", "codex", Role::Reviewer, review, 3, None),
                task("fixture-worker-import", "Import the approved ones", "muse", Role::Writer, Status::Waiting, 0, None),
            ]
        };
        // The three-worker fixture is one chain (write → review → import). It
        // folds to one row (docs/90 5.5, D32).
        let mut tasks = tasks;
        for i in 1..if many { 0 } else { tasks.len() } {
            let prev = tasks[i - 1].id.clone();
            tasks[i].after = vec![prev];
        }
        let waiting: HashMap<String, String> =
            if asking { HashMap::from([("fixture-worker-review".to_owned(), "Use baaz/session_search?".to_owned())]) } else { HashMap::new() };
        for task in &tasks {
            let id = task.worker_session.clone().unwrap_or_default();
            let mut row = crate::sidebar::local_started_row(&id, task.title.clone(), project.clone(), workspace.clone(), now);
            row.running = task.status == Status::Running && !waiting.contains_key(&id);
            row.approval_command = waiting.get(&id).cloned();
            // It was asked something: a row of no turns is a draft, not listed.
            row.turns = 1;
            self.session_list.update(cx, |list, cx| {
                list.sessions.retain(|one| one.id != id);
                list.sessions.push(row);
                list.set_worker_lead(&id, &lead, cx);
            });
        }
        self.session_list.update(cx, |list, cx| list.set_task_marks(&lead, task_marks(&tasks), cx));
        self.invalidate_list(cx);
        let (rows, summary) = workers_view(&tasks, at, &waiting, &HashMap::new());
        let runtime = lead_view.read(cx).runtime().clone();
        runtime.update(cx, |rt, cx| {
            rt.set_workers(rows, summary, cx);
            rt.set_workers_cost(spent.as_ref().and_then(cost_words), cx);
            rt.delegation.workers_open = Some(true);
            rt.delegation.summary_folded = folded;
            if question {
                rt.post_escalation("escalation-fixture", "task-fixture-worker-review", "Review them asks", "Question 34 has two right answers. Keep it?", vec!["Keep it".into(), "Drop it".into()], cx);
            }
        });
        Ok(())
    }

    /// `own-task` / `own-task:open`: the open session as a worker, with its
    /// task's card folded or open (capture).
    #[cfg(feature = "probe")]
    pub(crate) fn step_own_task(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let open = match rest.trim() {
            "" => false,
            "open" => true,
            other => return Err(format!("own-task: `{other}` is not open or nothing")),
        };
        let at = baaz_core::clock::now_ms() as i64;
        let criterion = |text: &str| baaz_core::tasks::Criterion { text: text.into(), proof: core::Proof::NotProven };
        let task = Task {
            id: "task-fixture-own".into(),
            lead_session: "fixture-lead".into(),
            title: "Fold the trip commands".into(),
            prompt: "On a phone the trip commands take the whole first screen. Fold them under one button, and keep them open on a wide screen.".into(),
            status: Status::Running,
            criteria: vec![criterion("At 390 the map shows without a scroll"), criterion("The tests pass")],
            scope: vec!["resources/js/trip".into(), "resources/css/trip.css".into()],
            used_tokens: 340_000,
            started_at: Some(at - 31 * 60_000),
            ..Task::blank()
        };
        let runtime = self.active.as_ref().ok_or("own-task: no open session")?.read(cx).runtime().clone();
        runtime.update(cx, |rt, cx| {
            rt.delegation.own_task_open = open;
            rt.set_own_task(task.lead_session.clone(), own_task(&task, "\u{201c}Calm phase C\u{201d}".into(), at), cx);
        });
        Ok(())
    }

    /// `fold-lead:folded` / `fold-lead:open`: the open session's chevron in
    /// the sidebar, pressed (capture).
    #[cfg(feature = "probe")]
    pub(crate) fn step_fold_lead(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let open = match rest.trim() {
            "folded" => false,
            "open" => true,
            other => return Err(format!("fold-lead: `{other}` is not folded or open")),
        };
        let lead = self.active_id(cx).ok_or("fold-lead: no open session")?;
        if !self.session_list.read(cx).worker_leads.values().any(|of| *of == lead) {
            return Err("fold-lead: the open session has no workers".into());
        }
        self.fold_lead(lead, open, cx);
        Ok(())
    }

    /// `workers-pane`: a stand-in worker opened beside the open session, as
    /// the Workers block's ↗ opens one (capture). Its lane is
    /// the window's scripted stand-in: nothing is sent anywhere.
    #[cfg(feature = "probe")]
    pub(crate) fn step_workers_pane(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if !crate::runtime::captures() {
            return Err("workers-pane opens a stand-in worker: captures only".into());
        }
        let workspace = self.current_project(cx).map(|p| p.root.to_string_lossy().into_owned()).ok_or("no project")?;
        self.open_worker(crate::providers::ProviderId::Codex, None, aui_protocol::PermissionMode::DenyUnmatched, None, workspace, |this, opened, cx| match opened {
            Ok(id) => {
                if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &id, cx) {
                    runtime.update(cx, |rt, cx| rt.send_or_queue("Review the 15 questions in questions.md against the three criteria.".into(), cx));
                }
                // As a real worker: its lead's block names it.
                if let Some(lead) = this.active.clone() {
                    let runtime = lead.read(cx).runtime().clone();
                    runtime.update(cx, |rt, _| {
                        if let Some(row) = rt.delegation.workers.iter_mut().find(|row| row.title.as_ref() == "Review them") {
                            row.id = id.clone().into();
                        }
                    });
                }
                this.session_list.update(cx, |list, _| {
                    if !list.sessions.iter().any(|row| row.id == id) {
                        list.sessions.push(crate::sidebar::local_started_row(&id, "Review them".into(), None, None, baaz_core::clock::now_local()));
                    }
                });
                this.open_worker_beside(&id, cx);
            }
            Err(why) => crate::baaz_log!("workers-pane: the stand-in did not open ({why})"),
        }, window, cx);
        Ok(())
    }
}

impl Orchestra {
    /// Keep [`Self::worker_offers`] by the rows of `tasks`.
    pub(super) fn note_offers(&mut self, tasks: &[Task]) {
        for task in tasks {
            let Some(worker) = &task.worker_session else { continue };
            let merged = task.role.writes() && task.status.settled() && task.status != Status::Landed && task.worktree.is_some();
            let more = task.status == Status::NeedsYou && core::over_budget(task, task.updated_at).is_some() && task.stop_reason().is_some();
            if merged || more {
                self.worker_offers.insert(worker.clone(), WorkerOffer { task: task.id.clone(), lead: task.lead_session.clone(), merged, more });
            } else {
                self.worker_offers.remove(worker);
            }
        }
    }
}

/// A worker as its runtime is now (docs/90 5.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkerLive {
    /// Open, but nothing of its own yet: a slow lane still opening.
    Starting,
    /// A turn is running.
    Working,
    /// Its turn ended and it has not reported.
    Idle,
}

/// [`WorkerLive`] for a worker's runtime.
/// What the workers spent, as the block and the goal pill word it:
/// `1.2M tokens · $3.40`, an estimate at API prices on a subscription,
/// "billed · amount not reported" for a per-token turn that reported
/// none (A-056). Compaction spend can precede the first finished turn.
pub(crate) fn cost_words(spent: &baaz_core::db::usage_daily::Totals) -> Option<String> {
    (spent.turns > 0 || spent.cost_usd > 0.0 || spent.estimate_usd > 0.0 || spent.missing_costs > 0).then(|| {
        let tokens = crate::usage_page::tokens_words(spent.tokens_in + spent.tokens_out);
        format!("{tokens} tokens \u{b7} {}", crate::usage_page::row_cost(spent))
    })
}

pub(crate) fn worker_live(rt: &crate::session::SessionRuntime) -> WorkerLive {
    if rt.last_assistant_text().is_none() && rt.session().is_none_or(|session| !session.turns.iter().any(|turn| !turn.blocks().is_empty())) {
        WorkerLive::Starting
    } else if rt.working() {
        WorkerLive::Working
    } else {
        WorkerLive::Idle
    }
}

/// `4m`, `1h 2m`: whole minutes from `start` to `now` (ms).
pub(super) fn minutes_words(start: i64, now: i64) -> String {
    let m = (now - start).max(0) / 60_000;
    if m < 60 {
        format!("{m}m")
    } else {
        format!("{}h {}m", m / 60, m % 60)
    }
}

/// What a task waits on its lead for, when it does: nothing here is the
/// person's to do.
fn asks_its_lead(task: &Task) -> Option<String> {
    let outside = task.out_of_scope().len();
    if outside > 0 && task.stop_reason().is_none() {
        return Some(format!("for its lead: {outside} file{} outside its scope", if outside == 1 { "" } else { "s" }));
    }
    task.question.as_ref().filter(|question| question.to == Asked::Lead).map(|_| "for its lead's answer".to_owned())
}

/// How many of a task's criteria only the person can judge.
fn yours_to_judge(task: &Task) -> usize {
    let lines = task.judged().and_then(|judged| judged.get("criteria")).and_then(Value::as_array);
    lines.map_or(0, |lines| lines.iter().filter(|line| line["state"] == "for you to judge").count())
}

/// What a row says of `lines` left to the person; nothing when there are none.
fn judge_words(lines: usize) -> String {
    if lines == 0 { String::new() } else { format!("{lines} for you to judge") }
}

/// [`task_marks`] of every lead in `tasks`.
pub(crate) fn marks_by_lead(tasks: Vec<Task>) -> Vec<(String, HashMap<String, crate::sidebar::TaskMark>)> {
    let mut by_lead: HashMap<String, Vec<Task>> = HashMap::new();
    for task in tasks {
        by_lead.entry(task.lead_session.clone()).or_default().push(task);
    }
    by_lead.into_iter().map(|(lead, tasks)| (lead, task_marks(&tasks))).collect()
}

/// Each task's mark on its worker's row ([`crate::sidebar::TaskMarks`]), one
/// for every worker, ended too; a task that needs the person and has no
/// worker session marks its lead's.
pub(crate) fn task_marks(tasks: &[Task]) -> HashMap<String, crate::sidebar::TaskMark> {
    let mut marks: HashMap<String, crate::sidebar::TaskMark> = HashMap::new();
    for task in tasks {
        let needs = (task.status == Status::NeedsYou && asks_its_lead(task).is_none()).then(|| needs_words(task));
        let live = needs.is_some() || !matches!(task.status, Status::Passed | Status::Failed | Status::Stopped | Status::Landed);
        let session = match (&task.worker_session, &needs) {
            (Some(worker), _) => worker,
            (None, Some(_)) => &task.lead_session,
            (None, None) => continue,
        };
        let mark = marks.entry(session.clone()).or_default();
        mark.live |= live;
        mark.working |= state_of(task) == aui::transcript::WorkerState::Running;
        mark.needs = mark.needs.take().or(needs);
    }
    marks
}

/// What a task that needs the person needs them for, in a line.
fn needs_words(task: &Task) -> String {
    let verdict = || task.verdict.as_ref()?.get("needs_you")?.as_str().map(str::to_owned);
    task.question.as_ref().map(|question| question.text.clone()).or_else(|| stop_words(task)).or_else(verdict).unwrap_or_else(|| "its task needs you".to_owned())
}

/// "spent 2.1M of 2M tokens · 3 commits, the check passes": a task Baaz
/// stopped before it reported, once its work is judged.
fn stop_words(task: &Task) -> Option<String> {
    let judged = task.verdict.as_ref()?.get("judged")?;
    let reason = task.stop_reason().filter(|_| task.status == Status::NeedsYou)?;
    let commits = match judged["commits"].as_u64() {
        None => String::new(),
        Some(0) => " · nothing committed".to_owned(),
        Some(n) => format!(" · {n} commit{}{}", if n == 1 { "" } else { "s" }, if judged["passed"] == true { ", the check passes" } else { "" }),
    };
    Some(format!("{reason}{commits}"))
}

/// Where a task stands, as the Workers block words it.
fn state_of(t: &Task) -> aui::transcript::WorkerState {
    use aui::transcript::WorkerState;
    match t.status {
        Status::Waiting => WorkerState::Waiting,
        Status::Queued => WorkerState::Starting,
        Status::Running => WorkerState::Running,
        Status::Reported | Status::Checking => WorkerState::Checking,
        // A-066: "passed" only with a criterion proven met; a task that
        // finished with none proven never reads as a verdict it did not get.
        // Plan 101 V1: a review reads by its outcome.
        Status::Passed | Status::Landed if t.review().is_some_and(|r| r.outcome == core::Outcome::Hold) => WorkerState::Held,
        Status::Passed if t.review().is_some() => WorkerState::Accepted,
        Status::Passed if some_criterion_not_met(t) => WorkerState::NotMet,
        Status::Passed if t.role == core::Role::Reviewer || !some_criterion_proven(t) => WorkerState::Unchecked,
        Status::Passed => WorkerState::Passed,
        Status::Failed => WorkerState::Failed,
        Status::NeedsYou if asks_its_lead(t).is_some() => WorkerState::Waiting,
        Status::NeedsYou => WorkerState::NeedsYou,
        Status::Stopped => WorkerState::Stopped,
        Status::Landed => WorkerState::Landed,
    }
}

/// A judged task's criteria, each with its state and what proved it.
fn criterion_lines(t: &Task) -> Option<Vec<aui::transcript::CriterionLine>> {
    use aui::transcript::{CriterionLine, CriterionState};
    let lines = t.judged()?.get("criteria")?.as_array()?;
    let line = |l: &Value| CriterionLine {
        text: l["criterion"].as_str().unwrap_or_default().to_owned().into(),
        state: match l["state"].as_str().unwrap_or_default() {
            "met" => CriterionState::Met,
            "not met" => CriterionState::NotMet,
            "for you to judge" => CriterionState::YourCall,
            _ => CriterionState::NotProven,
        },
        by: l["by"].as_str().unwrap_or_default().to_owned().into(),
    };
    Some(lines.iter().map(line).collect())
}

/// What the summary says of `t`'s screens; `None` with none captured.
fn screens_of(t: &Task, all: &[Task]) -> Option<aui::transcript::TaskScreens> {
    let looked = baaz_core::walks::looked(t, all);
    (!looked.is_empty()).then(|| aui::transcript::TaskScreens { key: t.id.clone().into(), words: baaz_core::walks::headline(&looked).into() })
}

/// `task` as its own worker's screen shows it; `lead` is the lead's title.
pub(crate) fn own_task(task: &Task, lead: String, now: i64) -> aui::transcript::OwnTask {
    let end = if task.status.settled() { task.updated_at.min(now) } else { now };
    let lines = criterion_lines(task).unwrap_or_default();
    let mut notes = Vec::new();
    if let Some(needs) = (task.status == Status::NeedsYou).then(|| asks_its_lead(task).map_or_else(|| needs_words(task), |what| format!("Waits {what}"))) {
        notes.push(("Why it stands still", needs));
    }
    notes.push(("What it was asked", task.prompt.clone()));
    if lines.is_empty() && !task.criteria.is_empty() {
        notes.push(("What done looks like", task.criteria.iter().map(|one| one.text.as_str()).collect::<Vec<_>>().join("\n")));
    }
    if !task.scope.is_empty() {
        notes.push(("The files it may change", task.scope.join(", ")));
    }
    aui::transcript::OwnTask {
        lead: lead.into(),
        state: state_of(task),
        used: core::budget_words(task, end).into(),
        notes: notes.into_iter().filter(|(_, words)| !words.trim().is_empty()).map(|(name, words)| (name.into(), words.into())).collect(),
        lines,
    }
}

/// A lead's tasks as the Workers block and the summary card show them.
/// `waiting`: a running worker waiting on the person, by worker session id,
/// with what it waits for ([`Harness::workers_waiting`]) — its row reads
/// Needs you with the tool beside it (docs/90 1.6). `live`: a
/// running worker's runtime ([`Harness::workers_live`]) — starting or idle
/// reads so beside its minutes (docs/90 5.5). Minutes count from each
/// task's `started_at` to `now`, so the block ticks with every refresh; a settled task's (ended, or needing the person) stop at its
/// `updated_at`. A chain (tasks
/// linked by `after`) whose every task ended — passed, failed, stopped or
/// landed — folds to one row, "A → B → C" (D32). A step stopped before it
/// started (one the lead replaced) is not part of that row, and tasks after
/// the same step are siblings, named once: "A → B, C" (docs/90 5.13).
pub(crate) fn workers_view(tasks: &[Task], now: i64, waiting: &HashMap<String, String>, live: &HashMap<String, WorkerLive>) -> (Vec<aui::transcript::WorkerRow>, Vec<aui::transcript::CriteriaTask>) {
    use aui::transcript::{CriteriaTask, WorkerRow, WorkerState};
    let label = |provider: &str| crate::providers::ProviderId::parse_known(provider).map(|p| p.label().to_owned()).unwrap_or_else(|| provider.to_owned());
    let row_of = |t: &Task| {
        let state = state_of(t);
        // A settled task's clock stopped when it settled (a stopped
        // worker's minutes kept growing).
        let end = if t.status.settled() { t.updated_at.min(now) } else { now };
        let elapsed = t.started_at.map(|at| minutes_words(at, end)).unwrap_or_default();
        let worker = t.worker_session.as_ref();
        let asked = worker.and_then(|worker| waiting.get(worker)).filter(|_| t.status == Status::Running);
        let (state, note) = match asked {
            Some(what) => (WorkerState::NeedsYou, what.clone()),
            // docs/90 2.7: never read as a report it did not make.
            None if stopped_without_reporting(t) => (state, "without reporting".to_owned()),
            None if t.status == Status::NeedsYou && asks_its_lead(t).is_some() => (state, asks_its_lead(t).unwrap_or_default()),
            None if t.status == Status::Passed && t.review().is_some_and(|r| !r.findings.is_empty()) => {
                (state, t.review().into_iter().flat_map(|r| r.counts()).collect::<Vec<_>>().join(" · "))
            }
            // It passed what could be checked; the rest waits for the person.
            None if t.status == Status::Passed && yours_to_judge(t) > 0 => {
                (state, judge_words(yours_to_judge(t)))
            }
            // Plan 101 F8: why Baaz stopped it, and what there is to take.
            None if stop_words(t).is_some() => (state, stop_words(t).unwrap_or_default()),
            None => match worker.and_then(|worker| live.get(worker)).filter(|_| t.status == Status::Running) {
                Some(WorkerLive::Starting) => (WorkerState::Starting, String::new()),
                Some(WorkerLive::Idle) => (state, "idle".to_owned()),
                _ => (state, String::new()),
            },
        };
        WorkerRow { id: t.worker_session.clone().unwrap_or_default().into(), title: t.title.clone().into(), provider: label(&t.provider).into(), state, note: note.into(), elapsed: elapsed.into(), tasks: Vec::new() }
    };
    // Chains: each task's chain is its first `after` link's, back to a task
    // with none; a chain is drawn where its last task stands.
    let head_of = |t: &Task| -> String {
        let mut at = t;
        for _ in 0..tasks.len() {
            match at.after.first().and_then(|id| tasks.iter().find(|p| &p.id == id)) {
                Some(prev) => at = prev,
                None => break,
            }
        }
        at.id.clone()
    };
    // How many `after` links back to its chain's head (siblings share it).
    let depth_of = |t: &Task| -> usize {
        let mut at = t;
        let mut depth = 0;
        for _ in 0..tasks.len() {
            match at.after.first().and_then(|id| tasks.iter().find(|p| &p.id == id)) {
                Some(prev) => (at, depth) = (prev, depth + 1),
                None => break,
            }
        }
        depth
    };
    let mut chains: Vec<(String, Vec<&Task>)> = Vec::new();
    for t in tasks {
        let head = head_of(t);
        match chains.iter_mut().find(|(h, _)| *h == head) {
            Some((_, members)) => members.push(t),
            None => chains.push((head, vec![t])),
        }
    }
    let mut rows = Vec::new();
    for (_, members) in chains {
        // Finished: every step is over. One that needs the person is not —
        // its own row says which step asks.
        let finished = members.len() > 1 && members.iter().all(|t| matches!(t.status, Status::Passed | Status::Failed | Status::Stopped | Status::Landed));
        if !finished {
            rows.extend(members.iter().map(|t| row_of(t)));
            continue;
        }
        // One line for the finished chain: its steps, its providers, the
        // state that matters most, and its whole time. A step stopped
        // before it ever started was replaced, not run: it is none of these.
        let ran: Vec<&Task> = members.iter().copied().filter(|t| !(t.status == Status::Stopped && t.started_at.is_none())).collect();
        let members = if ran.is_empty() { members } else { ran };
        let last = members.last().expect("a chain has a task");
        let worst = [Status::Failed, Status::Stopped].into_iter().find(|s| members.iter().any(|t| t.status == *s));
        // Nor does a review that held the work read as its last step's end.
        let held = members.iter().any(|t| state_of(t) == WorkerState::Held);
        let state = match worst {
            Some(s) => state_of(&Task { status: s, ..(*last).clone() }),
            None if held => WorkerState::Held,
            None => state_of(last),
        };
        let mut providers: Vec<String> = Vec::new();
        for t in &members {
            let name = label(&t.provider);
            if !providers.contains(&name) {
                providers.push(name);
            }
        }
        let start = members.iter().filter_map(|t| t.started_at).min();
        let end = members.iter().map(|t| t.updated_at).max().unwrap_or(now);
        rows.push(WorkerRow {
            id: last.worker_session.clone().unwrap_or_default().into(),
            title: steps_title(&members, &depth_of).into(),
            provider: providers.join(" · ").into(),
            state,
            note: judge_words(members.iter().map(|t| yours_to_judge(t)).sum()).into(),
            elapsed: start.map(|at| minutes_words(at, end)).unwrap_or_default().into(),
            tasks: members.iter().map(|t| state_of(t)).collect(),
        });
    }
    let summary = tasks
        .iter()
        .filter_map(|t| {
            let lines = criterion_lines(t)?;
            // Its result heads a review's lines, findings and all.
            let title = t.review().map_or_else(|| t.title.clone(), |review| format!("{}: {}", t.title, review.words()));
            Some(CriteriaTask { title: title.into(), provider: label(&t.provider).into(), lines, screens: screens_of(t, tasks) })
        })
        .collect();
    (rows, summary)
}
