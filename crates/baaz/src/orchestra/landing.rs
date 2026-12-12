//! Work that came back: asking about unproven work and landing a task.
use super::*;

impl Harness {
    /// Work that came back without passing its check (the check's own
    /// tool is missing here, say) lands when the person says so on Baaz's
    /// card in the lead's session, whatever its mode: an agent's word is not
    /// enough for it. Answers the tasks of `ids` they said yes to; with none
    /// to ask about, none.
    pub(super) fn ask_unproven(&mut self, lead: String, ids: Vec<String>, cx: &mut Context<Self>) -> gpui::Task<Result<Vec<String>, String>> {
        cx.spawn(async move |this, cx| {
            let mine = lead.clone();
            let unproven = cx
                .background_spawn(async move {
                    with_db(move |conn| ids.iter().filter_map(|id| crate::db::tasks::load(conn, id).ok().flatten()).filter(|task| task.lead_session == mine).filter_map(|task| unproven_why(&task).map(|why| (task, why))).collect::<Vec<_>>()).unwrap_or_default()
                })
                .await;
            let mut taken = Vec::new();
            for (task, why) in unproven {
                let (tx, rx) = futures::channel::oneshot::channel();
                let title = task.title.clone();
                let _ = this.update(cx, |this, cx| {
                    if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &lead, cx) {
                        runtime.update(cx, |rt, cx| rt.ask_unproven(&title, why, Box::new(move |answer| drop(tx.send(answer))), cx));
                    }
                });
                match rx.await {
                    Ok(Ok(())) => taken.push(task.id),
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
    pub(super) fn task_land_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let ids = texts(&call.params, "tasks");
        let skip = texts(&call.params, "skip_paths");
        if ids.is_empty() {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the tasks to land"))));
        }
        let lead = call.session.clone();
        let root = self.session_workspace(&lead, cx);
        let agreed = self.project_check(lead.clone(), std::path::PathBuf::from(&root), cx);
        let taken = self.ask_unproven(lead.clone(), ids.clone(), cx);
        // The Workers block says landed once the tasks do.
        let (saved, when_saved) = futures::channel::oneshot::channel::<()>();
        let block = lead.clone();
        cx.spawn(async move |this, cx| {
            if when_saved.await.is_ok() {
                let _ = this.update(cx, |this, cx| this.refresh_workers(&block, cx));
            }
        })
        .detach();
        cx.background_spawn(async move {
            let taken = match taken.await {
                Ok(taken) => taken,
                Err(why) => return call.answer(Err(refuse(Refusal::new(Code::WrongState, format!("nothing was landed: {why}"))))),
            };
            // docs/90 12.9: the check after each land is the project's.
            let check = match agreed.await {
                Ok(check) => check,
                Err(why) => return call.answer(Err(refuse(Refusal::new(Code::WrongState, format!("nothing was landed: {why}. Ask them, then land again"))))),
            };
            let answer = land_tasks(ids, &lead, std::path::Path::new(&root), &skip, check, taken, || { let _ = saved.send(()); });
            call.answer(answer.map_err(refuse));
        })
        .detach();
    }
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
