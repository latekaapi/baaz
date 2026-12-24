//! Work that came back: asking about unproven work and landing a task.
use super::*;

impl Harness {
    /// Work that came back without passing its check (the check's own
    /// tool is missing here, say) lands when the person says so on Baaz's
    /// card in the lead's session, whatever its mode: an agent's word is not
    /// enough for it. Answers the tasks of `ids` they said yes to, each with
    /// the commit they said it to; with none to ask about, none.
    pub(super) fn ask_unproven(&mut self, lead: String, ids: Vec<String>, cx: &mut Context<Self>) -> gpui::Task<Result<Taken, String>> {
        cx.spawn(async move |this, cx| {
            let mine = lead.clone();
            let unproven = cx
                .background_spawn(async move {
                    with_db(move |conn| ids.iter().filter_map(|id| crate::db::tasks::load(conn, id).ok().flatten()).filter(|task| task.lead_session == mine).filter_map(|task| unproven_why(&task).map(|why| (super::worker_work::tip_of(&task), task, why))).collect::<Vec<_>>()).unwrap_or_default()
                })
                .await;
            let mut taken = Taken::new();
            for (tip, task, why) in unproven {
                let (tx, rx) = futures::channel::oneshot::channel();
                let title = task.title.clone();
                let _ = this.update(cx, |this, cx| {
                    if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &lead, cx) {
                        runtime.update(cx, |rt, cx| rt.ask_unproven(&title, why, Box::new(move |answer| drop(tx.send(answer))), cx));
                    }
                });
                match rx.await {
                    Ok(Ok(())) => drop(taken.insert(task.id, tip)),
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
        let root = self.session_workspace(&lead, cx);
        let agreed = self.project_check(lead.clone(), std::path::PathBuf::from(&root), cx);
        let taken = self.ask_unproven(lead.clone(), ids.clone(), cx);
        cx.spawn(async move |this, cx| {
            // What the person has to answer before anything moves.
            let (dir, mine, asked) = (std::path::PathBuf::from(&root), lead.clone(), ids.clone());
            let steps = cx
                .background_spawn(async move {
                    let mut steps: Vec<String> = Vec::new();
                    if let Some(command) = Harness::project_check_waits(&dir) {
                        steps.push(format!("agree to the project's check `{command}` on the card in your session"));
                    }
                    let unproven = with_db(move |conn| asked.iter().filter_map(|id| crate::db::tasks::load(conn, id).ok().flatten()).filter(|t| t.lead_session == mine && unproven_why(t).is_some()).map(|t| t.title).collect::<Vec<_>>()).unwrap_or_default();
                    steps.extend(unproven.into_iter().map(|title| format!("say whether to take \"{title}\", which did not pass, on the card in your session")));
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
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| land_tasks(ids, &lead, std::path::Path::new(&root), &skip, check, taken)))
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
                // The Workers block says landed once the tasks do.
                this.refresh_workers(&lead, cx);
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

/// The work the person said yes to: task id → the commit it stood at.
/// `None` when git could not name it, which lands nothing.
pub(super) type Taken = HashMap<String, Option<String>>;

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
/// change on a branch of its own, waiting on the person.
pub(super) fn unproven_why(task: &core::Task) -> Option<String> {
    let verdict = task.verdict.as_ref()?;
    if task.status != Status::NeedsYou || task.worktree.is_none() || verdict["commits"].as_u64().unwrap_or(0) == 0 {
        return None;
    }
    if let (Some(check), Some(cause)) = (verdict["check"].as_str(), verdict["cause"].as_str()) {
        return Some(format!("The check ({check}) could not run here: {cause}"));
    }
    let mut why: Vec<String> = verdict["failures"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    // The last line a failed check printed is what went wrong in it.
    why.extend(verdict["tail"].as_str().and_then(|tail| tail.lines().rev().map(str::trim).find(|line| !line.is_empty())).map(str::to_owned));
    Some(if why.is_empty() { "Its check did not pass.".to_owned() } else { why.join(". ") })
}
