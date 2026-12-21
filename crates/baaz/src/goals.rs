//! Goals, the app's half: Baaz judges every goal turn
//! itself, on every provider — the check the condition names (docs/90 3.4;
//! the project's own found again each time, 3.5) when there is one, else
//! the provider's own goal status (Codex `complete`, Claude Code's
//! `goal_status` record) or Baaz's evaluator on the cheapest model (Muse,
//! ACP); with none of them, the person. It also keeps the
//! limits (15.4), the usage-limit wait, the stall rules, the Mac awake
//! (15.5), the relaunch's one carry-on (15.6; docs/90 3.10 on a provider that holds the goal) and the progress note (15.7).
//!
//! The session holds the record (`crate::session::goals`); this side only
//! reads it and answers with [`SessionRuntime::settle_goal`].
//!
//! Keyed by session id: the `goal` table, and the runtimes the registry
//! finds by id (no holder of its own).

use baaz_core::goals::{Goal, GoalState};
use gpui::{AppContext as _, Context, Entity};

use crate::app::Harness;
use crate::session::SessionRuntime;
use crate::wire::WireCall as _;

/// How long a goal's check may run.
const CHECK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// Lines of a failing check sent back to the agent.
const FAILING_TAIL_LINES: usize = 20;
/// How long a provider that holds the goal itself may take to start its own
/// next turn before Baaz sends the failing check (Gate 15 live: Codex
/// carried on by itself and Baaz's message queued behind it, unanswered).
pub(crate) const NATIVE_CONTINUE_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

fn now() -> i64 {
    baaz_core::clock::now_ms() as i64
}

/// When this run began: a goal last changed before it was left by an
/// earlier run (15.6); one changed since is this run's own.
static BOOT_MS: std::sync::OnceLock<i64> = std::sync::OnceLock::new();

/// Stamp this run's start (the window's first build), before any goal can
/// change.
pub(crate) fn note_boot() {
    BOOT_MS.get_or_init(now);
}

fn boot_ms() -> i64 {
    *BOOT_MS.get_or_init(now)
}

fn goal_last_turn(runtime: &Entity<SessionRuntime>, cx: &gpui::App) -> Option<String> {
    runtime.read(cx).delegation.goal.as_ref().and_then(|g| g.last_turn.clone())
}

/// The last `n` lines of `text`.
fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// `cargo test: failed (exit 101)`, `cargo test: passed`.
fn check_line(command: &str, outcome: &baaz_core::checks::Outcome) -> String {
    if outcome.passed {
        format!("{command}: passed")
    } else {
        match outcome.code {
            Some(code) => format!("{command}: failed (exit {code})"),
            None => format!("{command}: did not finish"),
        }
    }
}

impl Harness {
    /// A goal turn ended (`SessionEvent::GoalTurnEnded`): over a ceiling it
    /// pauses and asks; else the check (or the evaluator) decides between
    /// met and one more turn.
    pub(crate) fn goal_turn_ended(&mut self, runtime: Entity<SessionRuntime>, cx: &mut Context<Self>) {
        let (goal, reply, workspace, asks) = {
            let rt = runtime.read(cx);
            let Some(goal) = rt.delegation.goal.clone().filter(|g| matches!(g.state, GoalState::Running | GoalState::WaitingForYou)) else { return };
            (goal, rt.last_assistant_text().unwrap_or_default(), self.session_workspace(&rt.session_id, cx), rt.asks_the_person())
        };
        // docs/90 3.3: a turn that asked the person something is
        // never answered for them: the goal waits, nothing is sent.
        if asks {
            let reason = "Waiting for you: answer the agent, and the goal carries on.".to_owned();
            runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::WaitingForYou, None, Some(reason), None, cx));
            return;
        }
        // Answered (a card, inside the turn that just ended): judged as a
        // running goal again.
        let goal = Goal { state: GoalState::Running, ..goal };
        if runtime.read(cx).delegation.goal.as_ref().is_some_and(|g| g.state == GoalState::WaitingForYou) {
            runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::Running, None, None, None, cx));
        }
        if let Some(over) = goal.over_limit(now(), runtime.read(cx).store_totals()) {
            let reason = format!("Reached {over}. Resume to keep going.");
            runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::BudgetReached, None, Some(reason), None, cx));
            self.note_goal_progress(&runtime, &reply, &workspace, cx);
            return;
        }
        self.note_goal_progress(&runtime, &reply, &workspace, cx);
        // docs/90 3.5: the project's check is found again now, so a
        // test script the agent added during the goal is the one run.
        let check = if goal.project_check { baaz_core::goals::project_check_command(std::path::Path::new(&workspace)) } else { goal.check.clone() };
        if check != goal.check {
            runtime.update(cx, |rt, cx| {
                if let Some(g) = rt.delegation.goal.as_mut() {
                    g.check = check.clone();
                }
                rt.save_goal(cx);
            });
        }
        let goal = Goal { check: check.clone(), ..goal };
        let provider = runtime.read(cx).provider_kind();
        match check {
            Some(command) => self.run_goal_check(runtime, goal, command, workspace, cx),
            // With no check a native goal is met only on the provider's own
            // word, never on a turn's end: Codex says `complete`
            // (`SessionRuntime::provider_goal_status`) and works on by itself
            // until then.
            // On Muse its goal, held for this judgement, goes now (docs/90
            // 3.9).
            None if provider.has(provider::ProviderTrait::GoalCommand) => runtime.update(cx, |rt, cx| rt.send_native_pending(cx)),
            // Claude Code's word is in its own session file.
            None if provider.has(provider::ProviderTrait::GoalSlashCommand) => self.read_native_goal_verdict(runtime, goal, cx),
            None => self.run_goal_evaluator(runtime, goal, reply, cx),
        }
    }

    /// Claude Code's own verdict on its `/goal` (docs/90 3.5, probed): the
    /// newest `goal_status` record for this condition in the CLI's session
    /// file. Met settles Met; failed blocks with the CLI's reason; checked
    /// and not met leaves it working (the CLI paused its own loop, the
    /// stall rules nudge it); no record at all means this CLI gives no
    /// signal, so the person judges it.
    fn read_native_goal_verdict(&mut self, runtime: Entity<SessionRuntime>, goal: Goal, cx: &mut Context<Self>) {
        use baaz_core::transcripts::files::GoalVerdict;
        let (session, condition) = (goal.session.clone(), goal.condition.clone());
        let work = move || baaz_core::transcripts::files::claude_goal_verdict(&session, &condition);
        self.wire_call(cx, work, move |_, verdict, cx| {
            if runtime.read(cx).delegation.goal.as_ref().is_none_or(|g| g.state != GoalState::Running) {
                return;
            }
            match verdict {
                Some(GoalVerdict::Met(_)) => {
                    runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::Met, Some("met, by the agent's goal status".into()), None, None, cx));
                }
                Some(GoalVerdict::Failed(why)) => {
                    // Plain words: the pill's caption draws no Markdown.
                    let reason = format!("The agent's goal check says it cannot be met: {}", why.trim());
                    runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::Blocked, None, Some(reason), None, cx));
                }
                Some(GoalVerdict::Open) => {}
                None => runtime.update(cx, |rt, cx| rt.judge_by_person(cx)),
            }
        });
    }

    /// Run the goal's check: one the person named at once; the project's,
    /// which its file may declare, once they have agreed to it (docs/90
    /// 12.9). Not agreed, the goal needs them.
    fn run_goal_check(&mut self, runtime: Entity<SessionRuntime>, goal: Goal, command: String, workspace: String, cx: &mut Context<Self>) {
        if !goal.project_check {
            return self.run_agreed_goal_check(runtime, goal, command, workspace, cx);
        }
        let agreed = self.project_check(goal.session.clone(), std::path::PathBuf::from(&workspace), cx);
        cx.spawn(async move |this, cx| {
            let agreed = agreed.await;
            let _ = this.update(cx, |this, cx| {
                if runtime.read(cx).delegation.goal.as_ref().is_none_or(|g| g.state != GoalState::Running) {
                    return;
                }
                match agreed {
                    Ok(baaz_core::checks::Check::Command(command)) => this.run_agreed_goal_check(runtime, goal, command, workspace, cx),
                    // The check went while the person was asked.
                    Ok(baaz_core::checks::Check::Parse) => runtime.update(cx, |rt, cx| rt.judge_by_person(cx)),
                    Err(why) => {
                        let reason = if why == provider::shell_guard::OWNER_CONFIG_REFUSAL {
                            "The project's check installs into your own setup, so Baaz does not run it. Start the goal again with a check of its own."
                        } else {
                            "The project's check needs your yes before Baaz runs it. Press Resume and Baaz asks you again."
                        };
                        let reason = reason.to_owned();
                        runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::Blocked, None, Some(reason), None, cx));
                    }
                }
            });
        })
        .detach();
    }

    fn run_agreed_goal_check(&mut self, runtime: Entity<SessionRuntime>, goal: Goal, command: String, workspace: String, cx: &mut Context<Self>) {
        let run = command.clone();
        let work = move || {
            // In a worktree, its variables: the check sees what the session sees.
            let folder = std::path::Path::new(&workspace);
            let env = baaz_core::worktrees::env_for_folder(&crate::store::support_dir(), folder);
            baaz_core::checks::run(folder, &run, CHECK_DEADLINE, &env)
        };
        self.wire_call(cx, work, move |_, outcome, cx| {
            // The person may have paused or stopped it while the check ran.
            if runtime.read(cx).delegation.goal.as_ref().is_none_or(|g| g.state != GoalState::Running) {
                return;
            }
            let line = check_line(&command, &outcome);
            if outcome.passed {
                runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::Met, Some(line), None, None, cx));
            } else {
                let tail = last_lines(&outcome.tail, FAILING_TAIL_LINES);
                let next = goal.continue_text(Some((&command, &tail)));
                // The same failure three goal turns running: the agent is
                // not moving it, so the person decides (no more messages).
                let stuck = runtime.update(cx, |rt, _| rt.delegation.goal.as_mut().is_some_and(|g| g.note_failure(&tail)));
                if stuck {
                    // Plain words: the pill's caption draws no Markdown.
                    let reason = format!("{command} failed the same way {} turns running. It needs you: answer the agent, then Resume.", baaz_core::goals::SAME_FAILURE_LIMIT);
                    runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::Blocked, Some(line), Some(reason), None, cx));
                    return;
                }
                if !runtime.read(cx).provider_kind().has(provider::ProviderTrait::GoalCommand) {
                    runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::Running, Some(line), None, Some(next), cx));
                    return;
                }
                // The provider works on by itself while its goal is active:
                // the failing check is sent only if it stopped.
                runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::Running, Some(line), None, None, cx));
                let judged = goal_last_turn(&runtime, cx);
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(NATIVE_CONTINUE_GRACE).await;
                    runtime.update(cx, |rt, cx| {
                        let unmoved = rt.delegation.goal.as_ref().is_some_and(|g| g.state == GoalState::Running && g.last_turn == judged);
                        if unmoved && !rt.turn.turn_running() {
                            rt.send_or_queue(next, cx);
                        }
                    });
                })
                .detach();
            }
        });
    }

    /// Muse and ACP with no check command: the cheapest model reads the
    /// turn's last words and says MET or CONTINUE. With no utility model to
    /// ask, or not on a subscription, the goal keeps going until
    /// the person stops it (the ceilings bound it).
    fn run_goal_evaluator(&mut self, runtime: Entity<SessionRuntime>, goal: Goal, reply: String, cx: &mut Context<Self>) {
        let session_id = goal.session.clone();
        // A background model call only on a subscription.
        let subscription = |p: crate::providers::ProviderId| baaz_core::billing::mode(p) == baaz_core::billing::BillingMode::Subscription;
        let Some(provider) = self.session_lane_provider(&session_id, cx).filter(|p| self.utility_available(*p) && subscription(*p)) else {
            // docs/90 3.5: nothing judges it, so the person does; it works
            // on inside its limits (15.4).
            let next = goal.continue_text(None);
            runtime.update(cx, |rt, cx| {
                rt.judge_by_person(cx);
                rt.settle_goal(GoalState::Running, None, None, Some(next), cx)
            });
            return;
        };
        let prompt = baaz_core::goals::evaluator_prompt(&goal.condition, &reply);
        let model = self.utility_model(&session_id, cx);
        let muse = self.muse_side(provider, "baaz goal check", cx);
        let work = move || crate::utility::complete(provider, model.as_deref(), &prompt, muse);
        self.wire_call(cx, work, move |_, answer, cx| {
            if runtime.read(cx).delegation.goal.as_ref().is_none_or(|g| g.state != GoalState::Running) {
                return;
            }
            match answer {
                Ok(answer) if baaz_core::goals::evaluator_says_met(&answer) => {
                    runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::Met, Some("met, by Baaz's check of the reply".into()), None, None, cx));
                }
                other => {
                    if let Err(why) = other {
                        crate::baaz_log!("goal: the evaluator did not answer ({why}); the goal keeps going");
                    }
                    let next = goal.continue_text(None);
                    runtime.update(cx, |rt, cx| rt.settle_goal(GoalState::Running, Some("not met yet".into()), None, Some(next), cx));
                }
            }
        });
    }

    /// 15.7: every ten goal turns, and when it pauses, one project note
    /// "Goal progress · `<goal>`", replaced each time (its file is the
    /// title's slug); the count starts over.
    fn note_goal_progress(&mut self, runtime: &Entity<SessionRuntime>, reply: &str, workspace: &str, cx: &mut Context<Self>) {
        let Some(goal) = runtime.read(cx).delegation.goal.clone().filter(Goal::note_due) else { return };
        if workspace.is_empty() {
            return;
        }
        let done = crate::byline::excerpt_line(reply).unwrap_or_else(|| "see the session".to_owned());
        let left = if goal.state == GoalState::Running { "the goal is not met yet".to_owned() } else { goal.reason.clone().unwrap_or_else(|| goal.state.word().to_owned()) };
        let note = baaz_core::memory::Note {
            title: baaz_core::goals::progress_title(&goal.condition),
            description: format!("Where the goal \"{}\" stands", goal.condition),
            kind: "project".to_owned(),
            body: baaz_core::goals::progress_body(&goal, &done, &left),
        };
        let dir = baaz_core::memory::project_dir(std::path::Path::new(workspace));
        if let Err(why) = baaz_core::memory::save(&dir, &note) {
            crate::baaz_log!("goal: the progress note was not saved ({why})");
            return;
        }
        runtime.update(cx, |rt, cx| {
            if let Some(g) = rt.delegation.goal.as_mut() {
                g.turns_since_note = 0;
            }
            rt.save_goal(cx);
        });
    }

    /// A goal session's turn failed: a usage limit makes it wait for the
    /// reset and resume by itself (15.4).
    pub(crate) fn goal_turn_failed(&mut self, runtime: Entity<SessionRuntime>, error: Option<&str>, cx: &mut Context<Self>) {
        let rt = runtime.read(cx);
        if !rt.delegation.goal.as_ref().is_some_and(|g| g.state == GoalState::Running) || !error.is_some_and(baaz_core::goals::is_usage_limit) {
            return;
        }
        let windows: Vec<(f64, Option<i64>)> = rt.lane_usage().map(|r| r.windows.iter().map(|w| (w.used_fraction, w.resets_at)).collect()).unwrap_or_default();
        let at = baaz_core::goals::resume_at(baaz_core::goals::usage_reset_ms(&windows), now());
        runtime.update(cx, |rt, cx| rt.wait_goal_for_usage(at, cx));
    }

    /// Once a minute (with the task stall rules): a usage wait that is
    /// over resumes; a running goal that went quiet is nudged, interrupted
    /// and resent, then paused for the person (14.7's rules).
    pub(crate) fn goal_tick(&mut self, now: i64, cx: &mut Context<Self>) {
        for runtime in self.registry.runtimes(self.active.as_ref(), cx) {
            let (state, resume_at, stall, last) = {
                let rt = runtime.read(cx);
                let Some(goal) = rt.delegation.goal.as_ref() else { continue };
                (goal.state, goal.resume_at, goal.stall, rt.last_event_ms)
            };
            match state {
                GoalState::UsageWait if resume_at.is_some_and(|at| now >= at) => runtime.update(cx, |rt, cx| rt.end_usage_wait(cx)),
                GoalState::Running => {
                    // The pill's elapsed minutes move each tick.
                    // Stored too (docs/90 3.10): a quit keeps the time and
                    // the provider's count up to the last minute.
                    runtime.update(cx, |rt, cx| {
                        rt.save_goal(cx);
                        cx.emit(crate::session::RuntimeEvent::Changed);
                    });
                    let step = baaz_core::tasks::stall_step(now, last, stall);
                    runtime.update(cx, |rt, cx| match step {
                        baaz_core::tasks::StallStep::Wait => {}
                        baaz_core::tasks::StallStep::Reset => {
                            if let Some(g) = rt.delegation.goal.as_mut() {
                                g.stall = None;
                            }
                            rt.save_goal(cx);
                        }
                        baaz_core::tasks::StallStep::Nudge => {
                            if let Some(g) = rt.delegation.goal.as_mut() {
                                g.stall = Some((1, now));
                            }
                            let text = rt.delegation.goal.as_ref().map(Goal::nudge_text).unwrap_or_default();
                            rt.save_goal(cx);
                            rt.send_or_queue(text, cx);
                        }
                        baaz_core::tasks::StallStep::Interrupt => {
                            let text = rt.delegation.goal.as_mut().map(|g| {
                                g.stall = Some((2, now));
                                g.continue_text(None)
                            });
                            rt.save_goal(cx);
                            if rt.turn.turn_running() {
                                rt.interrupt(cx);
                            }
                            if let Some(text) = text {
                                rt.send_or_queue(text, cx);
                            }
                        }
                        baaz_core::tasks::StallStep::NeedsYou => {
                            if let Some(g) = rt.delegation.goal.as_mut() {
                                g.stall = None;
                            }
                            rt.pause_goal(Some("It went quiet: nudged, then interrupted, and still nothing.".into()), cx);
                        }
                    });
                }
                _ => {}
            }
        }
        self.update_keep_awake(cx);
    }

    /// 15.5: the Mac stays awake while any goal runs or waits, or any
    /// delegated worker is in a turn. One whose work waits to be landed is
    /// kept, and holds nothing: that can take the person days. And while a
    /// session runs, when the person asked for that so a paired phone can
    /// reach the Mac (Settings › Devices).
    pub(crate) fn update_keep_awake(&mut self, cx: &mut Context<Self>) {
        crate::keep_awake::hold(self.work_under_way(cx));
    }

    pub(crate) fn work_under_way(&self, cx: &Context<Self>) -> bool {
        self.registry.runtimes(self.active.as_ref(), cx).iter().any(|rt| rt.read(cx).delegation.goal.as_ref().is_some_and(|g| g.state.active()))
            || self.registry.orchestra.workers.keys().any(|worker| self.worker_in_turn(worker, cx))
            || crate::remote::bridge::RemoteBridge::global(cx)
                .is_some_and(|bridge| bridge.read(cx).file().wants_awake(!self.registry.iter_running(self.active.as_ref(), cx).is_empty()))
    }

    /// 15.6: a goal the last run left running is carried on once, never
    /// with its first message: "Continue from where you stopped", or, on a
    /// provider that holds the goal, its goal set again (docs/90 3.10,
    /// [`crate::session::SessionRuntime::carry_goal_after_restart`]); it
    /// opens in the background, like a resumed worker. Never in a capture.
    pub(crate) fn resume_goals_on_open(&mut self, cx: &mut Context<Self>) {
        if crate::runtime::captures() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let goals = cx
                .background_spawn(async move { crate::db::call(crate::db::path(), |opened| baaz_core::db::goals::active(&opened.conn).unwrap_or_default()).unwrap_or_default() })
                .await;
            let _ = this.update(cx, |this, cx| {
                // Only what an earlier run left: a goal this run already
                // changed is live here (Gate 15 live: a goal set in the
                // boot's first seconds was resent to itself).
                let boot = boot_ms();
                for goal in goals.into_iter().filter(|g| !g.resent && g.updated_at < boot) {
                    this.resume_goal_after_restart(goal, cx);
                }
            });
        })
        .detach();
    }

    /// Every running goal stored as the app quits
    /// ([`crate::session::SessionRuntime::save_goal_at_quit`]).
    pub(crate) fn save_goals_at_quit(&mut self, cx: &mut Context<Self>) {
        for runtime in self.registry.runtimes(self.active.as_ref(), cx) {
            runtime.update(cx, |rt, _| rt.save_goal_at_quit());
        }
    }

    fn resume_goal_after_restart(&mut self, mut goal: Goal, cx: &mut Context<Self>) {
        let session = goal.session.clone();
        goal.resent = true;
        // The time Baaz was closed is not time on the goal (docs/90 3.10).
        goal.restart_run(now());
        // Live already (its view opened with the boot): carry it on there.
        if let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), &session, cx) {
            runtime.update(cx, |rt, cx| rt.carry_goal_after_restart(goal, cx));
            self.update_keep_awake(cx);
            return;
        }
        // The mode the session last stood in; with none kept, the
        // default, which asks.
        let mode = self.session_list.read(cx).overrides.get(&session).and_then(|meta| crate::projects::parse_standing(meta.mode.as_deref()?)).unwrap_or_default().0;
        self.run_on_main(cx, move |this, window, cx| {
            let wanted = session.clone();
            this.reopen_worker(&wanted, mode, move |this, resumed, cx| match resumed {
                Ok(session) => {
                    if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &session, cx) {
                        runtime.update(cx, |rt, cx| rt.carry_goal_after_restart(goal, cx));
                    }
                    this.update_keep_awake(cx);
                }
                Err(why) => crate::baaz_log!("goal: {session} could not resume after the restart ({why})"),
            }, window, cx);
        });
    }
}

#[cfg(feature = "probe")]
impl Harness {
    /// `goal-fixture:<running|met|paused|offer|relaunch>` (
    /// captures, the 15.5 live check): the open session's goal pill in that
    /// state, or the offer chip, with no turn sent and no row written;
    /// keep-awake follows as it would. `relaunch` (docs/90 3.7) writes a
    /// paused row for the session and puts on the runtime what its open
    /// loads ([`crate::session::runtime::restored_goal`]): an error when
    /// nothing came back.
    #[cfg(feature = "probe")]
    pub(crate) fn step_goal_fixture(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let view = self.active.clone().ok_or("no open session")?;
        let runtime = view.read(cx).runtime().clone();
        let at = now();
        let fixture = |state: GoalState, check: &str, reason: Option<&str>| {
            let session = runtime.read(cx).session_id.clone();
            let mut g = Goal::new(&session, "codex", "the failing date tests pass", Some("cargo test".into()), true, baaz_core::goals::limits_for(provider::BillingMode::Subscription), at - 14 * 60_000);
            g.state = state;
            g.turns = 6;
            g.tokens = 212_400;
            g.last_check = Some(check.to_owned());
            g.reason = reason.map(str::to_owned);
            g.updated_at = at;
            g
        };
        let (goal, offer) = match rest.trim() {
            "running" => (Some(fixture(GoalState::Running, "cargo test: failed (exit 101)", None)), None),
            "met" => (Some(fixture(GoalState::Met, "cargo test: passed", None)), None),
            "paused" => (Some(fixture(GoalState::Paused, "cargo test: failed (exit 101)", Some("Paused by you."))), None),
            "offer" => (None, Some("the login test passes".to_owned())),
            "relaunch" => {
                let row = fixture(GoalState::Paused, "cargo test: failed (exit 101)", Some("Paused by you."));
                let session = row.session.clone();
                crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::save(&opened.conn, &row))
                    .ok_or("goal-fixture: baaz.db did not open")?
                    .map_err(|error| format!("goal-fixture: the paused goal was not saved ({error})"))?;
                let loaded = crate::session::runtime::restored_goal(&session).ok_or("goal-fixture: the stored goal did not come back")?;
                (Some(loaded), None)
            }
            other => return Err(format!("goal-fixture: `{other}` is not running, met, paused, offer or relaunch")),
        };
        runtime.update(cx, |rt, cx| {
            rt.delegation.goal = goal;
            rt.delegation.goal_offer = offer;
            cx.emit(crate::session::RuntimeEvent::Changed);
        });
        self.update_keep_awake(cx);
        crate::baaz_log!("goal-fixture: keep-awake held = {}", crate::keep_awake::held());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_reads_as_one_line_and_its_tail_is_short() {
        let failed = baaz_core::checks::Outcome { passed: false, code: Some(101), tail: (1..=30).map(|n| n.to_string()).collect::<Vec<_>>().join("\n"), seconds: 2 };
        assert_eq!(check_line("cargo test", &failed), "cargo test: failed (exit 101)");
        assert_eq!(last_lines(&failed.tail, 3), "28\n29\n30");
        let passed = baaz_core::checks::Outcome { passed: true, code: Some(0), tail: String::new(), seconds: 1 };
        assert_eq!(check_line("cargo test", &passed), "cargo test: passed");
    }
}
