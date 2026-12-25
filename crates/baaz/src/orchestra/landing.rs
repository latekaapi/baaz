//! Work that came back: asking about unproven work and landing a task.
use super::*;

impl Harness {
    /// Work that came back without passing its check (the check's own
    /// tool is missing here, say) lands when the person says so on Baaz's
    /// card in the lead's session, whatever its mode: an agent's word is not
    /// enough for it. Answers the tasks of `ids` they said yes to, each with
    /// the commit they said it to; with none to ask about, none.
    pub(super) fn ask_unproven(&mut self, lead: String, root: std::path::PathBuf, ids: Vec<String>, cx: &mut Context<Self>) -> gpui::Task<Result<Taken, String>> {
        cx.spawn(async move |this, cx| {
            let mine = lead.clone();
            let unproven = cx.background_spawn(async move { unproven_of(&mine, ids, &root) }).await;
            let mut taken = Taken::new();
            for (tip, task, why) in unproven {
                let (tx, rx) = futures::channel::oneshot::channel();
                // A task Baaz stopped may well have passed its check.
                let state = if task.stop_reason().is_some() {
                    "which stopped before it reported"
                } else if !task.out_of_scope().is_empty() {
                    "which changed files outside its scope"
                } else {
                    "which did not pass its check"
                };
                let headline = format!("Bring in “{}”, {state}?", task.title);
                let agreed = Took { tip, why: why.clone() };
                let _ = this.update(cx, |this, cx| {
                    if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &lead, cx) {
                        runtime.update(cx, |rt, cx| rt.ask_unproven(&task.title, headline, why.words(), Box::new(move |answer| drop(tx.send(answer))), cx));
                    }
                });
                match rx.await {
                    Ok(Ok(())) => drop(taken.insert(task.id, agreed)),
                    Ok(Err(no)) => return Err(no),
                    Err(_) => return Err("the session that asked is closed".to_owned()),
                }
            }
            Ok(taken)
        })
    }

    /// `task_land`: the caller's passed tasks (watched
    /// sessions included) land in the caller's own folder one at a time,
    /// with its check after each ([`baaz_core::land`]). A land that would
    /// touch the person's uncommitted files stops with them and the two
    /// ways on; `skip_paths` takes the second.
    ///
    /// Plan 101 F3: the call never waits on a person. When the land needs
    /// a card answered first (the project's check, new or changed; work
    /// that did not pass), it answers `waiting_for_you` at once and the
    /// lead's turn can end; Baaz lands once the person answers and tells
    /// the lead what happened. Plan 101 F1: a land already under way for
    /// one of the tasks answers `already_landing` and starts nothing.
    pub(super) fn task_land_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let ids = texts(&call.params, "tasks");
        let skip = texts(&call.params, "skip_paths");
        if ids.is_empty() {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the tasks to land"))));
        }
        if let Some((id, waits)) = ids.iter().find_map(|id| self.registry.orchestra.landing.get(&(call.session.clone(), id.clone())).map(|w| (id.clone(), w.clone()))) {
            return call.answer(Ok(json!({"already_landing": waits, "task": id, "note": "a land of this task is already under way; nothing new was started. You are told when it ends"})));
        }
        let lead = call.session.clone();
        set_landing(self, &lead, &ids, "the land is starting");
        // Plan 101 V1: passed work with criteria nobody judged, or that a
        // reviewer did not pass, lands only with the lead's reason.
        let reason = text(&call.params, "accept_unreviewed");
        let (mine, asked, root) = (lead.clone(), ids.clone(), self.session_workspace(&lead, cx));
        cx.spawn(async move |this, cx| {
            let open = cx.background_spawn(async move { unreviewed_of(&mine, asked, std::path::Path::new(&root)) }).await;
            let _ = this.update(cx, |this, cx| {
                if open.is_empty() || reason.is_some() {
                    return this.land_now(call, ids, skip, Accepting { reason, open }, cx);
                }
                for id in &ids {
                    this.registry.orchestra.landing.remove(&(lead.clone(), id.clone()));
                }
                call.answer(Err(refuse(nobody_passed(&open))));
            });
        })
        .detach();
    }

    /// The land itself, once its criteria are accounted for: `accepting` has
    /// those nobody passed and why the lead takes them.
    fn land_now(&mut self, call: PaneCall, ids: Vec<String>, skip: Vec<String>, accepting: Accepting, cx: &mut Context<Self>) {
        let lead = call.session.clone();
        let root = self.session_workspace(&lead, cx);
        let agreed = self.project_check(lead.clone(), std::path::PathBuf::from(&root), cx);
        let taken = self.ask_unproven(lead.clone(), std::path::PathBuf::from(&root), ids.clone(), cx);
        cx.spawn(async move |this, cx| {
            // What the person has to answer before anything moves.
            let (dir, mine, asked) = (std::path::PathBuf::from(&root), lead.clone(), ids.clone());
            let steps = cx
                .background_spawn(async move {
                    let mut steps: Vec<String> = Vec::new();
                    if let Some(command) = Harness::project_check_waits(&dir) {
                        steps.push(format!("agree to the project's check `{command}` on the card in your session"));
                    }
                    let unproven = unproven_of(&mine, asked, &dir).into_iter().map(|(_, task, _)| task.title);
                    steps.extend(unproven.map(|title| format!("say whether to take \"{title}\", which did not pass, on the card in your session")));
                    steps
                })
                .await;
            let mut waiting = Some(call);
            if !steps.is_empty() {
                let step = steps.join("; and ");
                let _ = this.update(cx, |this, _| set_landing(this, &lead, &ids, &format!("waiting for the person to {step}")));
                if let Some(call) = waiting.take() {
                    call.answer(Ok(json!({"waiting_for_you": step, "tasks": ids, "note": "Nothing has landed yet. End your turn: Baaz lands the work once the person answers on the card, and tells you what happened. Do not call task_land again meanwhile."})));
                }
            }
            let taken = match taken.await {
                Ok(taken) => Ok(taken),
                Err(why) => Err(refuse(Refusal::new(Code::WrongState, format!("nothing was landed: {why}")))),
            };
            // docs/90 12.9: the check after each land is the project's.
            let check = match taken {
                Ok(taken) => match agreed.await {
                    Ok(check) => Ok((check, taken)),
                    Err(why) => Err(refuse(Refusal::new(Code::WrongState, format!("nothing was landed: {why}. Ask them, then land again")))),
                },
                Err(no) => Err(no),
            };
            let answer = match check {
                Ok((check, taken)) => {
                    let _ = this.update(cx, |this, _| set_landing(this, &lead, &ids, "the land is running, with the project's check after it"));
                    let (ids, lead, root, skip) = (ids.clone(), lead.clone(), root.clone(), skip.clone());
                    // A panic in the land must still end it here, so `landing` clears.
                    cx.background_spawn(async move {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| land_tasks(ids, &lead, std::path::Path::new(&root), &skip, check, taken, accepting)))
                            .unwrap_or_else(|_| Err(Refusal::new(Code::WrongState, "the land stopped on an internal error; check the folder with git status before trying again")))
                            .map_err(refuse)
                    })
                    .await
                }
                Err(no) => Err(no),
            };
            let _ = this.update(cx, |this, cx| {
                for id in &ids {
                    this.registry.orchestra.landing.remove(&(lead.clone(), id.clone()));
                }
                if let Ok(answer) = &answer {
                    this.settle_closed_questions(answer, cx);
                }
                // The Workers block says landed once the tasks do, and what
                // was chained after them starts: a yes counts as passed.
                this.refresh_workers(&lead, cx);
                this.release_waiting(lead.clone(), cx);
                match waiting.take() {
                    Some(call) => call.answer(answer),
                    // The lead's call was answered `waiting_for_you`: Baaz
                    // tells it how the land it asked for went.
                    None => this.tell_lead(&lead, land_told(&ids, &answer), cx),
                }
            });
        })
        .detach();
    }
}

impl Harness {
    /// `task_merged`: the lead brought a task's work in by hand; it closes
    /// when all of it is in the lead's branch.
    pub(super) fn task_merged_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let Some(id) = text(&call.params, "task") else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the task"))));
        };
        let lead = call.session.clone();
        self.mark_task_merged(id, lead, true, move |_, outcome, _| call.answer(outcome.map_err(refuse)), cx);
    }

    /// Mark as merged, from the ⋯ menu of a worker's session: the same as the lead's.
    pub(crate) fn mark_worker_merged(&mut self, cx: &mut Context<Self>) {
        let Some(WorkerOffer { task, lead, merged: true, .. }) = self.worker_offer(cx).cloned() else { return };
        self.mark_task_merged(task, lead, false, |this, outcome, cx| {
            this.overlays.update(cx, |overlays, cx| match outcome {
                Ok(_) => overlays.toast("Marked as merged", "Its work is in the project's branch. The task is closed.", cx),
                Err(why) => overlays.toast("Not marked as merged", why.message, cx),
            });
        }, cx);
    }

    /// What the open session's ⋯ menu offers for its task, when it is a
    /// worker's.
    pub(crate) fn worker_offer<'a>(&'a self, cx: &'a gpui::App) -> Option<&'a WorkerOffer> {
        let session = &self.active.as_ref()?.read(cx).rt(cx).session_id;
        self.registry.orchestra.worker_offers.get(session)
    }

    /// Give it more, from the ⋯ menu of a worker Baaz stopped at its budget:
    /// a default budget on top of what it used, and it goes on from where it
    /// stopped. The person's say, so a lead's ceiling does not hold it.
    pub(crate) fn give_worker_more(&mut self, cx: &mut Context<Self>) {
        let Some(WorkerOffer { task, lead, more: true, .. }) = self.worker_offer(cx).cloned() else { return };
        cx.spawn(async move |this, cx| {
            let given = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut task = crate::db::tasks::load(conn, &task).ok().flatten().ok_or_else(|| Refusal::new(Code::NotFound, "its task is gone"))?;
                        let ran = task.started_at.map_or(0, |at| (task.updated_at - at).max(0) / 60_000);
                        let more = Budget::default();
                        task.give(Budget { tokens: task.used_tokens.saturating_add(more.tokens), minutes: u32::try_from(ran).unwrap_or(u32::MAX).saturating_add(more.minutes) }, now())?;
                        save_task(conn, &task);
                        Ok(task)
                    })
                    .unwrap_or_else(|| Err(Refusal::new(Code::WrongState, "Baaz's database is not open")))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match given {
                    Ok(task) => {
                        let words = format!("the person gave this task more: {} tokens and {} minutes in all. Go on from where you stopped, commit as you go, and call report when it is done.", core::token_words(task.budget.tokens), task.budget.minutes);
                        this.reach_worker(&task, move |this, opened, cx| match opened.map(|worker| this.registry.find_runtime(this.active.as_ref(), &worker, cx)) {
                            Ok(Some(runtime)) => drop(super::messages::steer_or_send(&runtime, baaz_core::origin::from_baaz(&words), cx)),
                            Ok(None) => {}
                            Err(why) => crate::baaz_log!("orchestra: a worker that was given more could not be reached ({why})"),
                        }, cx);
                        this.serve_again(&task, cx);
                    }
                    Err(why) => this.overlays.update(cx, |overlays, cx| {
                        overlays.toast("It was not given more", why.message, cx);
                    }),
                }
                this.refresh_workers(&lead, cx);
            });
        })
        .detach();
    }

    fn mark_task_merged(&mut self, id: String, lead: String, by_lead: bool, then: impl FnOnce(&mut Self, Result<Value, Refusal>, &mut Context<Self>) + 'static, cx: &mut Context<Self>) {
        if self.registry.orchestra.landing.contains_key(&(lead.clone(), id.clone())) {
            return then(self, Err(Refusal::new(Code::WrongState, format!("a land of task {id} is under way"))), cx);
        }
        let root = std::path::PathBuf::from(self.session_workspace(&lead, cx));
        let mine = lead.clone();
        cx.spawn(async move |this, cx| {
            let outcome = cx.background_spawn(async move { worker_work::mark_merged(&id, by_lead.then_some(mine.as_str()), &root) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(answer) = &outcome {
                    this.settle_closed_questions(answer, cx);
                    this.refresh_workers(&lead, cx);
                    this.release_waiting(lead, cx);
                }
                then(this, outcome, cx);
            });
        })
        .detach();
    }
}

/// The tasks of `ids`, `lead`'s own, that land only on the person's yes:
/// each with the commit it stands at and why it did not pass. One whose
/// work is in `root`'s branch already needs none. Blocking.
fn unproven_of(lead: &str, ids: Vec<String>, root: &std::path::Path) -> Vec<(Option<String>, Task, Unproven)> {
    let (state, all) = (crate::store::support_dir(), all_tasks());
    with_db(move |conn| ids.iter().filter_map(|id| crate::db::tasks::load(conn, id).ok().flatten()).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|task| task.lead_session == lead)
        .filter_map(|task| {
            let why = unproven(&task, &all, &state, root)?;
            (!worker_work::is_in(&state, root, &task)).then(|| (worker_work::tip_of(&task), task, why))
        })
        .collect()
}

/// What nobody passed of `lead`'s passed tasks in `ids`
/// ([`open_at_land`]), a line each under its task's title. Work that is
/// in `root`'s branch already only closes. Blocking.
fn unreviewed_of(lead: &str, ids: Vec<String>, root: &std::path::Path) -> Vec<String> {
    let (state, all) = (crate::store::support_dir(), all_tasks());
    let mut open = Vec::new();
    for task in ids.iter().filter_map(|id| all.iter().find(|task| &task.id == id)) {
        if task.lead_session == lead && task.status == Status::Passed && !worker_work::is_in(&state, root, task) {
            open.extend(open_at_land(task, &all, &state, root).into_iter().filter(|line| !open.contains(line)).collect::<Vec<_>>());
        }
    }
    open
}

/// What nobody passed of `task` and of the earlier work it brings into
/// `root`'s branch, a line each. Blocking.
pub(super) fn open_at_land(task: &Task, all: &[Task], state: &std::path::Path, root: &std::path::Path) -> Vec<String> {
    let mut open = not_passed(task, all);
    open.extend(worker_work::open_before(task, all, |from| worker_work::is_in(state, root, from)));
    open
}

/// What of `task` nobody passed ([`core::unreviewed`]), a line each.
pub(super) fn not_passed(task: &Task, all: &[Task]) -> Vec<String> {
    core::unreviewed(task, all).into_iter().map(|line| format!("- {}: {line}", task.title)).collect()
}

/// A land's refusal of work with `open` lines.
pub(super) fn nobody_passed(open: &[String]) -> Refusal {
    Refusal::new(
        Code::WrongState,
        format!("nothing was landed. Nobody has passed these:\n{}\nHave them reviewed (delegate with reviews), or land again with accept_unreviewed and your reason: it is kept on the task and the person sees it", open.join("\n")),
    )
}

/// The work the person said yes to, by task id.
pub(super) type Taken = HashMap<String, Took>;

/// What a yes on the card was to.
pub(super) struct Took {
    /// The commit the work stood at; `None` when git could not name it,
    /// which lands nothing.
    pub tip: Option<String>,
    /// What the card said of it.
    pub why: Unproven,
}

/// Why work that came back without passing needs the person, as the card
/// says it.
#[derive(Clone)]
pub(super) struct Unproven {
    why: String,
    /// What of it nobody passed, but for its check's own lines.
    open: Vec<core::Open>,
    /// What nobody passed of other work it brings in, a line each.
    before: Vec<String>,
}

impl Unproven {
    pub fn words(&self) -> String {
        let mut out = self.why.clone();
        let mut also = |text: String| out = format!("{}. {text}.", out.trim_end_matches('.'));
        if !self.open.is_empty() {
            also(format!("Nobody has passed: {}", self.open.iter().map(|open| format!("{} ({})", open.what, open.by)).collect::<Vec<_>>().join("; ")));
        }
        if !self.before.is_empty() {
            also(format!("It brings in work nobody has passed in full: {}", self.before.iter().map(|line| line.trim_start_matches("- ")).collect::<Vec<_>>().join("; ")));
        }
        out
    }

    /// Whether a yes to `was` covers this: nothing new is said against it.
    /// A review that started or accepted meanwhile takes nothing back.
    pub fn stands_as(&self, was: &Self) -> bool {
        self.why == was.why && self.open.iter().all(|now| was.open.iter().any(|then| now.stands_as(then))) && self.before.iter().all(|now| was.before.iter().any(|then| same_line(then, now)))
    }
}

/// Whether two lines of what is open are the same one. What was not over
/// then may stand elsewhere now, and is the same until it says something.
pub(super) fn same_line(a: &str, b: &str) -> bool {
    let of = |line: &str| line.split(" (not over: ").next().map(str::to_owned);
    a == b || (a.contains(" (not over: ") && b.contains(" (not over: ") && of(a) == of(b))
}

/// What a land takes though nobody passed it.
pub(super) struct Accepting {
    /// Why, in the lead's words.
    pub reason: Option<String>,
    /// The lines that were open when it said so.
    pub open: Vec<String>,
}

impl Accepting {
    /// Whether the reason was given with `line` open ([`same_line`]).
    pub fn covers(&self, line: &str) -> bool {
        self.reason.is_some() && self.open.iter().any(|was| same_line(was, line))
    }
}

/// Record what `lead`'s land of `ids` waits for now.
fn set_landing(this: &mut Harness, lead: &str, ids: &[String], waits: &str) {
    for id in ids {
        this.registry.orchestra.landing.insert((lead.to_owned(), id.clone()), waits.to_owned());
    }
}

/// Plan 101 F3: the lead's wake after a land that waited for the person.
pub(super) fn land_told(ids: &[String], answer: &Result<Value, String>) -> String {
    let body = match answer {
        Ok(result) => result.to_string(),
        Err(refusal) => refusal.clone(),
    };
    format!("The land that waited for the person ({}) is over. As task_land gives it:\n{body}", ids.join(", "))
}

/// Why `task` came back with work that did not pass, when it did: a judged
/// change on a branch of its own, waiting on the person; then what a yes
/// leaves out, and what else it brings into `root`'s branch. Blocking.
pub(super) fn unproven(task: &core::Task, all: &[Task], state: &std::path::Path, root: &std::path::Path) -> Option<Unproven> {
    let mut why = came_back(task)?;
    let verdict = task.verdict.as_ref();
    let mut also = |text: String| {
        why = format!("{}. {text}.", why.trim_end_matches('.'));
    };
    let files: Vec<&str> = verdict.and_then(|v| v["preserved"]["files"].as_array()).into_iter().flatten().filter_map(Value::as_str).collect();
    match files[..] {
        [] => {}
        [one] => also(format!("It never committed {one}, so that is not in this; it is saved")),
        _ => also(format!("It never committed {} files, so those are not in this; they are saved", files.len())),
    }
    if let Some(failed) = verdict.and_then(|v| v["preserve_failed"].as_str()) {
        also(format!("Not in this: {failed}"));
    }
    for brought in task.judged().and_then(|v| v["brings_in"].as_array()).into_iter().flatten().filter_map(Value::as_str) {
        also(format!("It brings in {brought}"));
    }
    // What a reviewer holds against it, and what nobody judged; a check's
    // own lines are said above.
    let open = core::unreviewed(task, all).into_iter().filter(|open| !open.by.starts_with("the check") && open.by != "no check ran").collect();
    let before = worker_work::open_before(task, all, |from| worker_work::is_in(state, root, from));
    Some(Unproven { why, open, before })
}

/// Why `task` needs the person, when it has work they could still take.
fn came_back(task: &core::Task) -> Option<String> {
    let verdict = task.judged()?;
    if task.status != Status::NeedsYou || task.worktree.is_none() {
        return None;
    }
    // Baaz stopped it before it reported: that comes first.
    let stopped = task.stop_reason().map(|reason| format!("Baaz stopped it before it reported: {reason}"));
    let cause = verdict["cause"].as_str();
    match (verdict["commits"].as_u64(), cause) {
        (Some(0), _) | (None, None) => return None,
        // Nothing is known of its commits; the land reads them again.
        (None, Some(cause)) => return Some(stopped.into_iter().chain([cause.to_owned()]).collect::<Vec<_>>().join(". ")),
        (Some(_), _) => {}
    }
    if let (Some(check), Some(cause)) = (verdict["check"].as_str(), cause) {
        return Some(stopped.into_iter().chain([format!("The check ({check}) could not run here: {cause}")]).collect::<Vec<_>>().join(". "));
    }
    if let (Some(stopped), Some(true)) = (&stopped, verdict["passed"].as_bool()) {
        return Some(format!("{stopped}. What it committed passes {}.", verdict["check"].as_str().unwrap_or("its check")));
    }
    let mut why: Vec<String> = stopped.into_iter().collect();
    why.extend(verdict["failures"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned));
    // The last line a failed check printed is what went wrong in it.
    // Out of its scope alone, its check passed.
    why.extend(verdict["tail"].as_str().filter(|_| verdict.get("out_of_scope").is_none()).and_then(|tail| tail.lines().rev().map(str::trim).find(|line| !line.is_empty())).map(str::to_owned));
    Some(if why.is_empty() { "Its check did not pass.".to_owned() } else { why.join(". ") })
}
