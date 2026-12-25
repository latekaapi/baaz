//! Starting work: the orchestration tools that list, open and delegate, the models and efforts a worker may take, and a worker from its start to its stop.
use super::*;

/// Apply a start result to the current queued attempt on the database
/// writer. A missing, replaced or unsaved task must never receive a brief.
fn update_queued(task: &Task, apply: impl FnOnce(&mut Task) -> Option<Effect> + Send + 'static) -> Option<Task> {
    let (id, generation) = (task.id.clone(), task.generation);
    with_db(move |conn| match crate::db::tasks::update_queued(conn, &id, generation, apply) {
        Ok(current) => current,
        Err(error) => {
            crate::baaz_log!("orchestra: could not save the start of {id} ({error})");
            None
        }
    }).flatten()
}

/// How a reviewer's inputs that Baaz made begin: a retry replaces them.
const UNDER_REVIEW: &str = "The change under review: ";
const BAAZ_RAN: &str = "Baaz ran ";

/// How much of a diff a reviewer opens with; `changes_read` has the rest.
const DIFF_GIVEN: usize = 24_000;

/// The change `writer` made, for its reviewer: the commit it stands at, and
/// its files and diff in words. `None` when git does not say. Blocking.
fn change_under_review(writer: &Task) -> Option<(String, String)> {
    let dir = std::path::PathBuf::from(writer.worktree.as_deref()?);
    let (from, tip) = (writer.own_base()?.to_owned(), worker_work::tip_of(writer)?);
    let read = |args: &[&str]| baaz_core::git_ops::run_git_large(&dir, args, std::time::Duration::from_secs(20)).ok();
    let range = format!("{from}..{tip}");
    let (stat, diff) = (read(&["diff", "--stat=160", &range])?, read(&["diff", "--no-color", "--no-ext-diff", &range])?);
    let id = &writer.id;
    let shown = match diff.char_indices().nth(DIFF_GIVEN) {
        Some((at, _)) => format!("{}\n(cut here: read the rest a file at a time with changes_read, task {id})", &diff[..at]),
        None => diff,
    };
    Some((tip.clone(), format!("{UNDER_REVIEW}\"{}\", {from}..{tip}. changes_read with task {id} reads it again, and with version base a file as it was before.\n{stat}\n{shown}", writer.title)))
}

/// What `reviewer` reads, each writer's work at the commit it stands at now,
/// and in words the change of the one whose worktree it opens in. Blocking.
fn given_to_read(reviewer: &Task, all: &[Task]) -> (Vec<core::Reading>, Option<String>) {
    let opens_in = core::followed(reviewer, all);
    let change = opens_in.map(|writer| (&writer.id, change_under_review(writer), writer));
    let mut reading: Vec<core::Reading> = all
        .iter()
        .filter(|writer| writer.role.writes() && reviewer.reads(&writer.id))
        .map(|writer| {
            // The one it opens in: the very commit its diff is of, if any.
            let tip = match &change {
                Some((id, given, _)) if **id == writer.id => given.as_ref().map(|(tip, _)| tip.clone()),
                _ => stands_at(writer),
            };
            core::Reading::of(writer, tip, reviewer, now())
        })
        .collect();
    let words = change.map(|(id, given, writer)| {
        let mut words = match given {
            Some((_, words)) => words,
            None => format!("{UNDER_REVIEW}Baaz could not read what \"{}\" changed. Read it with changes_read, task {id}, and name in not_checked what you could not see.", writer.title),
        };
        let before = worker_work::open_before(writer, all, |from| from.status == Status::Landed);
        if !before.is_empty() {
            words.push_str(&format!("\nIt goes on from earlier work, which lands with it and which nobody has passed in full:\n{}\nYour accept passes these too: hold if one of them still stands.", before.join("\n")));
        }
        if let Some(seen) = baaz_core::walks::for_reviewer(writer) {
            words.push_str(&format!("\n{seen}"));
        }
        // An accept passes what its reviewer was told of, and no more.
        if let Some(read) = reading.iter_mut().find(|read| read.task == *id) {
            read.before = before;
        }
        words
    });
    (reading, words)
}

/// The commit `writer`'s work stands at: its worktree's, else the one it was
/// judged at (the worktree goes with a land). Blocking.
fn stands_at(writer: &Task) -> Option<String> {
    worker_work::tip_of(writer).or_else(|| writer.judged().and_then(|verdict| verdict["tip"].as_str()).map(str::to_owned))
}

/// `worker`, a reviewer, was sent more: it reads the work as it stands now,
/// and its next word is about that. Blocking.
pub(super) fn reads_again(worker: &str) {
    let all = all_tasks();
    let Some(reviewer) = all.iter().find(|t| t.worker_session.as_deref() == Some(worker) && !t.reading.is_empty()) else { return };
    let tips: Vec<Option<String>> = reviewer.reading.iter().map(|read| all.iter().find(|t| t.id == read.task).and_then(stands_at)).collect();
    let id = reviewer.id.clone();
    with_db(move |conn| {
        let Some(mut task) = crate::db::tasks::load(conn, &id).ok().flatten() else { return };
        task.keep_review();
        for (read, tip) in task.reading.iter_mut().zip(tips) {
            (read.tip, read.at) = (tip, now());
        }
        save_task(conn, &task);
    });
}

/// Plan 101 F10: what `command` says in the worktree under review, for its
/// reviewer. Blocking.
fn proof_run(dir: &std::path::Path, lead: &std::path::Path, command: &str) -> String {
    let at = baaz_core::git_ops::run_git_large(dir, &["rev-parse", "--short", "HEAD"], std::time::Duration::from_secs(20)).map(|tip| format!(" at {}", tip.trim())).unwrap_or_default();
    let (passed, tail, environment) = worker_work::run_task_check(dir, command, Some(lead));
    let ended = match environment {
        Some(cause) => format!("it could not run ({cause})"),
        None if passed => "it exits 0".to_owned(),
        None => "it fails".to_owned(),
    };
    format!("{BAAZ_RAN}`{command}` in the worktree under review{at}: {ended}. The end of its output:\n{tail}")
}

impl Harness {
    pub(super) fn caller_facts(&self, session: &str, cx: &gpui::App) -> Option<CallerFacts> {
        let runtime = self.registry.find_runtime(self.active.as_ref(), session, cx)?;
        let runtime = runtime.read(cx);
        Some(CallerFacts {
            provider: runtime.provider_kind(),
            mode: runtime.mode(),
            person_started_turn: runtime.turn_is_the_persons(),
        })
    }

    /// The service's hook for an orchestration tool.
    pub(crate) fn orchestra_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        match call.tool.as_str() {
            names::AGENTS_AVAILABLE => {
                let answer = self.agents_available(cx);
                call.answer(Ok(answer));
            }
            names::DELEGATE => self.delegate_call(call, cx),
            names::TASK_STATUS => self.task_status_call(call, cx),
            names::TASK_STOP => self.task_stop_call(call, cx),
            names::TASK_SEND => self.task_send_call(call, cx),
            names::SESSION_LIST => {
                let answer = self.session_list_answer(&call.session, &call.root, &call.params, cx);
                call.answer(Ok(answer));
            }
            names::SESSION_SEND => match (text(&call.params, "session").or_else(|| text(&call.params, "sessionId")), text(&call.params, "text")) {
                (Some(to), Some(words)) => self.session_send_call(call, to, words, cx),
                _ => call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the session and the text")))),
            },
            names::SESSION_WATCH => self.session_watch_call(call, cx),
            names::SESSION_NEW => self.session_new_call(call, cx),
            names::TASK_WAIT => self.task_wait_call(call, cx),
            names::TASK_LAND => self.task_land_call(call, cx),
            names::TASK_MERGED => self.task_merged_call(call, cx),
            names::REPORT => self.report_call(call, cx),
            names::ESCALATE => self.escalate_call(call, cx),
            names::SCREENS_WALK => self.screens_walk_call(call, cx),
            names::SCREENS_OPEN => self.screens_open_call(call, cx),
            other => call.answer(Err(refuse(Refusal::new(Code::NotFound, format!("{other} is not built yet"))))),
        }
    }

    /// `session_list`: Baaz's sessions as the person
    /// sees them in the sidebar — the shown title (their rename first, then
    /// the generated one: the row's label), provider, project, state, and
    /// whether a turn runs and whether it is open in Baaz (what
    /// `session_send` and `session_watch` need). Newest first, this project
    /// unless `scope` is `all`; hidden, archived and side sessions are left
    /// out. Read on every call, so a rename shows on the next one.
    pub(crate) fn session_list_answer(&self, caller: &str, root: &std::path::Path, params: &Value, cx: &gpui::App) -> Value {
        const MOST: usize = 40;
        let list = self.session_list.read(cx);
        let all = text(params, "scope").as_deref() == Some("all");
        let root = root.to_string_lossy();
        let project = list.projects.resolve(Some(&root), None).map(|p| p.id.clone());
        let live: HashMap<String, bool> = self
            .registry
            .runtimes(self.active.as_ref(), cx)
            .iter()
            .map(|rt| {
                let rt = rt.read(cx);
                (rt.session_id.clone(), rt.working())
            })
            .collect();
        let mut rows: Vec<&baaz_core::sidebar::SessionEntry> = list
            .sessions
            .iter()
            .filter(|row| !row.hidden && !row.archived && !row.side_marker && !list.side_sessions.contains(&row.id))
            .filter(|row| all || project.is_none() || row.project == project)
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.updated));
        let total = rows.len();
        let sessions: Vec<Value> = rows
            .into_iter()
            .take(MOST)
            .map(|row| {
                let running = live.get(&row.id).copied().unwrap_or(row.running);
                let state = match row.session_state() {
                    baaz_core::sidebar::SessionState::NeedsYou(baaz_core::sidebar::NeedKind::Approval) => "needs the person (an approval)",
                    baaz_core::sidebar::SessionState::NeedsYou(baaz_core::sidebar::NeedKind::Question) => "needs the person (a question)",
                    _ if running => "working",
                    baaz_core::sidebar::SessionState::Failed => "failed",
                    _ => "idle",
                };
                let mut v = json!({
                    "session": row.id,
                    "link": baaz_core::origin::session_link(&row.id),
                    "title": row.label,
                    "provider": row.provider.as_str(),
                    "state": state,
                    "running": running,
                    "open": live.contains_key(&row.id),
                });
                if let Some(name) = &row.project_name {
                    v["project"] = json!(name);
                }
                if row.id == caller {
                    v["you"] = json!(true);
                }
                v
            })
            .collect();
        let mut answer = json!({"sessions": sessions, "scope": if all || project.is_none() { "all" } else { "project" }});
        if total > MOST {
            answer["more"] = json!(format!("{} older sessions not listed", total - MOST));
        }
        answer
    }

    /// `session_new` (twice): a new session that runs the
    /// agent's prompt at once, nested under the session that opened it in
    /// the sidebar (the `opened` table keeps that across restarts). It
    /// opens in the background like a worker ([`Self::open_worker`]) — the
    /// person stays where they are — but carries no task: nothing checks it
    /// or wakes the caller. It opens in the caller's folder, on the
    /// caller's provider unless another is named, in the caller's
    /// permission mode. With `draft` the prompt instead waits in its
    /// composer, unsent (a parcel keyed to its id). A toast offers Open.
    ///
    /// docs/90 12.3: a session an agent opened opens none of its own
    /// except in a turn the person started there (12.9), and one session opens at most [`OPENS_AN_HOUR`].
    pub(super) fn session_new_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let Some(prompt) = text(&call.params, "prompt").filter(|p| !p.trim().is_empty()) else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "give the prompt the new session should start from"))));
        };
        let Some(CallerFacts { provider: caller_provider, mode, person_started_turn }) = self.caller_facts(&call.session, cx) else {
            return call.answer(Err(refuse(Refusal::new(Code::NotFound, "your session is not open in Baaz"))));
        };
        let provider_id = match text(&call.params, "provider") {
            Some(named) => match crate::providers::ProviderId::parse_known(&named) {
                Some(id) => id,
                None => return call.answer(Err(refuse(Refusal::new(Code::BadArgument, format!("unknown provider `{named}` (agents_available lists them)"))))),
            },
            None => caller_provider,
        };
        // docs/90 12.9 (b): unless the person asks for it here.
        let opened_by_agent = self.registry.orchestra.agent_opened.contains(&call.session) || self.registry.orchestra.workers.contains_key(&call.session);
        if opened_by_agent && !person_started_turn {
            return call.answer(Err(refuse(Refusal::new(
                Code::TooDeep,
                "an agent opened this session, so it opens another only when the person asks for it here: do the work here, or say in your reply what should be started",
            ))));
        }
        let root = call.root.to_string_lossy().into_owned();
        let project = self.session_list.read(cx).projects.resolve(Some(&root), None).map(|p| p.id.clone());
        let title = text(&call.params, "title").filter(|t| !t.trim().is_empty());
        let model = match text(&call.params, "model").map(|word| self.model_for(provider_id, &word, cx)).transpose() {
            Ok(model) => model,
            Err(refusal) => return call.answer(Err(refuse(refusal))),
        };
        // docs/90 5.7: an asked effort, checked as delegate's is.
        let effort = match text(&call.params, "effort") {
            None => None,
            Some(word) => match self.effort_for(provider_id, &word, cx) {
                Ok(effort) => baaz_core::projects::parse_effort(&effort),
                Err(refusal) => return call.answer(Err(refuse(refusal))),
            },
        };
        // Owner 2026-11-28: the new session runs the prompt at once, nested
        // under the session that opened it; only a draft the person asked
        // for waits unsent in its composer.
        let draft = call.params.get("draft").and_then(Value::as_bool).unwrap_or(false);
        let Some(mode) = push_guarded_mode(caller_provider, mode, provider_id, mode) else {
            return call.answer(Err(refuse(push_unguarded(provider_id))));
        };
        let opener = call.session.clone();
        let asked_at = now();
        if let Err(minutes) = self.registry.orchestra.opens.room(&opener, OPENS_AN_HOUR, asked_at) {
            return call.answer(Err(refuse(Refusal::new(
                Code::WrongState,
                format!("you opened {OPENS_AN_HOUR} sessions in the last hour, the most an agent may: do this one here, or ask the person to open it (there is room again in {minutes} min)"),
            ))));
        }
        self.registry.orchestra.opens.note(opener.clone(), asked_at);
        self.run_on_main(cx, move |this, window, cx| {
            this.open_worker(provider_id, model, mode, project, root, move |this, opened, cx| match opened {
                Ok(id) => {
                    if let Some(title) = title.clone() {
                        this.set_override(&id, |meta| meta.name = Some(title), cx);
                    }
                    this.registry.orchestra.agent_opened.insert(id.clone());
                    this.session_list.update(cx, |list, cx| list.set_worker_lead(&id, &opener, cx));
                    let (row, by, at) = (id.clone(), opener.clone(), baaz_core::clock::now_ms() as i64);
                    cx.background_spawn(async move {
                        crate::db::call(crate::db::path(), move |opened| {
                            if let Err(why) = baaz_core::db::opened::record(&opened.conn, &row, &by, at) {
                                crate::baaz_log!("orchestra: session_new {row} not recorded ({why})");
                            }
                        });
                    })
                    .detach();
                    let headline = format!("New session: {}", title.clone().unwrap_or_else(|| prompt.chars().take(48).collect()));
                    let state = if draft {
                        this.browser.update(cx, |browser, _| browser.agent.hold_parcel_for(&id, crate::browser::Parcel::Text(prompt.clone())));
                        this.overlays.update(cx, |o, cx| o.toast_open(headline, "Your prompt waits in its composer, unsent.", &id, cx));
                        "opened under yours; the prompt waits in its composer, unsent, for the person to review and send"
                    } else {
                        // docs/90 11.9: the agent's words,
                        // so they go out under its session's name and draw
                        // as one origin row, never as the person's bubble.
                        let from = this.session_list.read(cx).sessions.iter().find(|row| row.id == opener).map(|row| row.label.clone()).unwrap_or_else(|| "another session".into());
                        let message = baaz_core::origin::from_session(&from, &opener, &prompt);
                        if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &id, cx) {
                            runtime.update(cx, |rt, cx| {
                                if effort.is_some() {
                                    rt.set_effort_for_agent(effort, cx);
                                }
                                rt.send_or_queue(message, cx);
                            });
                        }
                        this.overlays.update(cx, |o, cx| o.toast_open(headline, "Working on your prompt.", &id, cx));
                        "opened under yours and working on the prompt; the person sees it in the sidebar. Its result is not sent back to you (that is delegate)"
                    };
                    crate::baaz_log!("orchestra: session_new {id} for {opener} (draft {draft})");
                    // docs/90 6.10: the link the transcript opens.
                    call.answer(Ok(json!({"session": id, "link": baaz_core::origin::session_link(&id), "state": state})));
                }
                Err(why) => {
                    this.registry.orchestra.opens.take_back(&opener, asked_at);
                    call.answer(Err(refuse(Refusal::new(Code::ProviderUnavailable, format!("the new session did not open: {why}")))))
                }
            }, window, cx);
        });
    }

    /// The models an agent may name for `id` (with
    /// none listed, an agent shelled out to `codex --help` for a minute to
    /// find one): Claude Code's known aliases; otherwise what an open
    /// session of that provider's catalog lists, else (Codex) the ids an
    /// earlier `model/list` read in this run named. Each `{id, name,
    /// default}`; empty when nothing has been read yet.
    pub(super) fn models_for(&self, id: crate::providers::ProviderId, cx: &gpui::App) -> Vec<Value> {
        if id.as_str() == "claude-code" {
            return baaz_core::providers::claude_code_models().iter().map(|m| json!({"id": m.id})).collect();
        }
        let mut seen = std::collections::HashSet::new();
        let mut rows: Vec<Value> = self
            .registry
            .live(self.active.as_ref())
            .iter()
            .map(|view| view.read(cx).rt(cx))
            .filter(|rt| rt.provider_kind() == id)
            .flat_map(|rt| rt.listed_models())
            .filter(|(model, _, _)| seen.insert(model.clone()))
            .map(|(model, name, default)| json!({"id": model, "name": name, "default": default}))
            .collect();
        if rows.is_empty() && id == crate::providers::ProviderId::Codex {
            rows = crate::providers::codex_cached_model_ids().into_iter().map(|model| json!({"id": model})).collect();
        }
        rows
    }

    /// The effort levels an agent may name for `id`: what an open session
    /// of that provider offers for its model now (the composer's own
    /// list), across every such session; empty when none is open (then the
    /// provider itself checks the word).
    pub(super) fn efforts_for(&self, id: crate::providers::ProviderId, cx: &gpui::App) -> Vec<String> {
        let mut levels: Vec<aui_protocol::ReasoningEffort> = Vec::new();
        for view in self.registry.live(self.active.as_ref()) {
            let rt = view.read(cx).rt(cx);
            if rt.provider_kind() != id {
                continue;
            }
            for level in rt.agent_effort_levels() {
                if !levels.contains(&level) {
                    levels.push(level);
                }
            }
        }
        levels.sort_by_key(|level| *level as u8);
        levels.into_iter().filter_map(|level| baaz_core::projects::effort_string(Some(level))).collect()
    }

    /// docs/90 5.7: `word` as an effort `id` takes: a level the
    /// provider lists (when an open session has listed them), else any
    /// level Baaz knows. Its stored spelling.
    pub(super) fn effort_for(&self, id: crate::providers::ProviderId, word: &str, cx: &gpui::App) -> Result<String, Refusal> {
        check_effort(id.label(), word, &self.efforts_for(id, cx))
    }

    /// `word` as a model id of `id` ([`check_model`]). Claude Code
    /// takes ids its aliases do not list, so a word it does not know passes.
    pub(super) fn model_for(&self, id: crate::providers::ProviderId, word: &str, cx: &gpui::App) -> Result<String, Refusal> {
        let listed: Vec<(String, String)> = self
            .models_for(id, cx)
            .iter()
            .filter_map(|row| {
                let id = row["id"].as_str()?;
                Some((id.to_owned(), row["name"].as_str().unwrap_or(id).to_owned()))
            })
            .collect();
        check_model(id.label(), word, &listed).or_else(|refusal| if id == crate::providers::ProviderId::ClaudeCode { Ok(word.to_owned()) } else { Err(refusal) })
    }

    /// `agents_available`: per provider, whether it can take a task now.
    pub(super) fn agents_available(&self, cx: &mut Context<Self>) -> Value {
        use baaz_core::provider_status::{Auth, Installed};
        let statuses = self.provider_statuses(cx).to_vec();
        let agents: Vec<Value> = crate::providers::ProviderId::all()
            .into_iter()
            .map(|id| {
                let status = statuses.iter().find(|s| s.provider == id);
                let installed = status.is_some_and(|s| matches!(s.installed, Installed::Yes { .. }));
                let signed_in = status.is_some_and(|s| matches!(s.auth, Auth::SignedIn { .. }));
                let billing = baaz_core::billing::mode_from_status(id, status);
                let enabled = baaz_core::provider_status::provider_enabled(id);
                let models = self.models_for(id, cx);
                let efforts = self.efforts_for(id, cx);
                json!({
                    "provider": id.as_str(),
                    "name": id.label(),
                    "ready": installed && signed_in && enabled,
                    "signed_in": signed_in,
                    "billing": billing.map(|b| format!("{b:?}").to_lowercase()),
                    "models": if models.is_empty() { json!("not read yet: omit model for the provider's default") } else { json!(models) },
                    "steers": baaz_core::providers::capability_state(id, provider::Capability::SteerTurn).allows_attempt(),
                    "efforts": if efforts.is_empty() { json!("not read yet: name one (low, medium, high, xhigh …) and the provider checks it, or omit for its default") } else { json!(efforts) },
                })
            })
            .collect();
        json!({"agents": agents, "limits": {"depth": core::MAX_DEPTH, "writers": core::MAX_WRITERS, "sessions_an_hour": OPENS_AN_HOUR, "messages_an_hour": MESSAGES_AN_HOUR, "budget": {"tokens": Budget::default().tokens, "minutes": Budget::default().minutes, "note": "tokens are new input and output; input re-read from the provider's cache is not counted"}}})
    }

    /// `delegate`: make the task, then start its worker (or leave it
    /// waiting on its `after` links).
    pub(super) fn delegate_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let params = call.params.clone();
        // docs/90 6.7: a long brief comes as a file the lead wrote.
        let prompt = match words_or_brief_file(&params, "task", &call.root) {
            Ok(Some(prompt)) => Some(prompt),
            Ok(None) => text(&params, "prompt"),
            Err(refusal) => return call.answer(Err(refuse(refusal))),
        };
        let Some(prompt) = prompt else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "say what the worker should do (task, or brief_file for a long brief)"))));
        };
        // Plan 101 F10: naming work to review makes a reviewer.
        let reviews = text(&params, "reviews");
        let role = match Role::parse(text(&params, "role").as_deref().or(reviews.as_ref().map(|_| "reviewer"))) {
            Ok(role) => role,
            Err(r) => return call.answer(Err(refuse(r))),
        };
        let proofs = texts(&params, "proofs");
        if role.writes() && (reviews.is_some() || !proofs.is_empty()) {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "reviews and proofs are for a reviewer (or helper); a writer goes on from work with base"))));
        }
        // Each runs by itself, so each is judged by itself too.
        let unfit = |line: &&String| provider::shell_guard::refuses_owner_config(line) || provider::shell_guard::push_in(line, &|name| provider::shell_guard::git_alias(&call.root, name)).is_some();
        if let Some(line) = proofs.iter().find(unfit) {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, format!("`{line}` is no proof: a proof reads the work and says something, and changes nothing outside it")))));
        }
        if !proofs.is_empty() && reviews.is_none() {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "proofs run in the worktree under review: name its task in reviews"))));
        }
        // Plan 101 V4: the screens this work shows on; the project's own when
        // the lead names none.
        let walk = match baaz_core::walks::read(&params["walk"]) {
            Ok(walk) if role.writes() || walk.is_empty() => walk,
            Ok(_) => return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "walk is for a writer: a reviewer is given the captures of the work it reviews")))),
            Err(why) => return call.answer(Err(refuse(Refusal::new(Code::BadArgument, why)))),
        };
        let projects_walk = (role.writes() && params["walk"].is_null()).then(|| call.root.clone());
        let provider = text(&params, "provider").unwrap_or_else(|| "claude-code".into());
        let Some(provider_id) = crate::providers::ProviderId::parse_known(&provider) else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, format!("unknown provider `{provider}` (agents_available lists them)")))));
        };
        // A reviewer or helper must run Read-only; a provider with no
        // Read-only mode (ACP) cannot hold it.
        if !role.writes() && !provider_id.descriptor().modes.iter().any(|m| m.id == aui_protocol::PermissionMode::DenyUnmatched) {
            return call.answer(Err(refuse(Refusal::new(Code::ProviderUnavailable, format!("{} has no Read-only mode, so it cannot review; pick another provider", provider_id.label())))));
        }
        // docs/90 5.7: a reviewer's or helper's scope is the files it
        // should look at, moved into its brief. It runs Read-only, so only a
        // path that is not there — a file it would have to write (Gate 14's
        // live run: the reviewer was asked to save review.json) — is
        // refused; its findings travel in its report, which a chained task
        // receives as an input.
        let root_dir = call.root.clone();
        let mut inputs = texts(&params, "inputs");
        let mut scope = texts(&params, "scope");
        if !role.writes() && !scope.is_empty() {
            let absent: Vec<&String> = scope.iter().filter(|path| !root_dir.join(path.trim_end_matches(['*', '/'])).exists()).collect();
            if !absent.is_empty() {
                let names = absent.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(", ");
                return call.answer(Err(refuse(Refusal::new(
                    Code::BadArgument,
                    format!("a reviewer or helper reads and writes no file, and {names} is not there to read: its findings come back in its report, and a task chained after it gets that report as an input. Name only files to look at in scope, or make it a writer"),
                ))));
            }
            inputs.push(format!("Look at: {}", scope.join(", ")));
            scope.clear();
        }
        // docs/90 5.7: the effort asked for, checked against what the
        // provider offers, set on the worker before its first send.
        let effort = match text(&params, "effort") {
            None => None,
            Some(word) => match self.effort_for(provider_id, &word, cx) {
                Ok(effort) => Some(effort),
                Err(refusal) => return call.answer(Err(refuse(refusal))),
            },
        };
        let model = match text(&params, "model").map(|word| self.model_for(provider_id, &word, cx)).transpose() {
            Ok(model) => model,
            Err(refusal) => return call.answer(Err(refuse(refusal))),
        };
        let Some(CallerFacts { provider: lead_provider, mode: lead_mode, .. }) = self.caller_facts(&call.session, cx) else {
            return call.answer(Err(refuse(Refusal::new(Code::NotFound, "this session is not open in Baaz"))));
        };
        let lead_provider = lead_provider.as_str().to_owned();
        let criteria = match criteria_of(&params, "criteria") {
            Ok(criteria) => criteria,
            Err(refusal) => return call.answer(Err(refuse(refusal))),
        };
        let asked = Budget {
            tokens: params.pointer("/budget/tokens").and_then(Value::as_u64).unwrap_or(Budget::default().tokens),
            minutes: params.pointer("/budget/minutes").and_then(Value::as_u64).map(|m| u32::try_from(m).unwrap_or(u32::MAX)).unwrap_or(Budget::default().minutes),
        };
        let status = self.provider_statuses(cx).iter().find(|s| s.provider == provider_id);
        let billing = baaz_core::billing::mode_from_status(provider_id, status).unwrap_or_default();
        let budget = asked.within(Budget::most(billing));
        let caller = call.session.clone();
        let root = call.root.to_string_lossy().into_owned();
        let continues = text(&params, "base");
        if continues.is_some() && !role.writes() {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "base is where a writer goes on from; to have work looked at, chain the reviewer with after"))));
        }
        let task = Task {
            id: format!("task-{}", uuid::Uuid::new_v4().simple()),
            lead_session: caller.clone(),
            lead_provider,
            provider: provider_id.as_str().to_owned(),
            model,
            role,
            title: text(&params, "title").unwrap_or_else(|| prompt.chars().take(60).collect()),
            prompt,
            inputs,
            criteria,
            check: text(&params, "check"),
            scope,
            budget,
            after: texts(&params, "after"),
            reviews,
            proofs,
            walk,
            continues,
            effort: effort.clone(),
            created_at: now(),
            updated_at: now(),
            ..Task::blank()
        };
        if worker_mode(&task, lead_mode).is_none() {
            return call.answer(Err(refuse(push_unguarded(provider_id))));
        }
        // docs/90 12.9: Baaz runs a writer's check itself, and the commands a
        // reviewer is given the output of: the person agrees to them as one.
        let runs = if role.writes() { task.check.clone() } else { Some(task.proofs.join("; ")).filter(|line| !line.is_empty()) };
        let agreed = self.agree_check(&call.session, &call.root, runs, cx);
        cx.spawn(async move |this, cx| {
            let Some(asker) = Asker::agreed(call, agreed, &this, cx).await else { return };
            // The person may have answered much later: never wider than the
            // lead is now.
            let now_mode = this.update(cx, |this, cx| this.caller_facts(&task.lead_session, cx).map(|facts| facts.mode)).ok().flatten();
            let Some(mode) = now_mode.and_then(|lead_mode| worker_mode(&task, lead_mode)) else {
                return asker.answer(Err(refuse(push_unguarded(provider_id))), &this, cx);
            };
            // Off the UI thread: the limits read every task.
            let made = cx
                .background_spawn(async move {
                    let mut task = task;
                    task.continues = task.continues.take().map(super::worker_work::task_named);
                    if let Some(root) = projects_walk {
                        task.walk = baaz_core::project::read_for(&root).walk;
                    }
                    with_db(move |conn| -> Result<Task, Refusal> {
                        let all = crate::db::tasks::load_all(conn).map_err(|e| Refusal::new(Code::WrongState, e.to_string()))?;
                        let parent = all.iter().find(|t| t.worker_session.as_deref() == Some(caller.as_str()) && !t.status.settled());
                        task.depth = core::child_depth(parent)?;
                        task.parent = parent.map(|p| p.id.clone());
                        if let Some(missing) = task.after.iter().find(|id| !all.iter().any(|t| &t.id == *id)) {
                            return Err(Refusal::new(Code::NotFound, format!("no task {missing} to wait for")));
                        }
                        if let Some(id) = &task.reviews {
                            let read = all.iter().find(|t| &t.id == id).ok_or_else(|| Refusal::new(Code::NotFound, format!("no task {id} to review")))?;
                            if read.lead_session != task.lead_session {
                                return Err(Refusal::new(Code::NotYours, format!("task {id} is another session's")));
                            }
                            let waits = task.after.contains(id);
                            let why = if !read.role.writes() {
                                Some(format!("task {id} is a {}'s, and changed nothing to review", read.role.as_str()))
                            } else if read.status == Status::Landed {
                                Some(format!("task {id} has landed: its work is in this folder, so say what to look at in the task"))
                            } else if read.worktree.is_none() && !waits {
                                Some(format!("task {id} has no worktree yet ({}): name it in after too, and the review starts when it passes", read.status.as_str()))
                            } else if !task.proofs.is_empty() && !waits && !read.status.settled() {
                                Some(format!("task {id} is {}, and proofs would run under its worker: name it in after too, and the review starts when it passes", read.status.as_str()))
                            } else {
                                None
                            };
                            if let Some(why) = why {
                                return Err(Refusal::new(Code::WrongState, why));
                            }
                        }
                        if let Some(from) = task.continues.as_ref().and_then(|from| all.iter().find(|t| &t.id == from)) {
                            if from.lead_session != task.lead_session {
                                return Err(Refusal::new(Code::NotYours, format!("task {} is another session's", from.id)));
                            }
                            if from.status == Status::Landed {
                                return Err(Refusal::new(Code::WrongState, format!("task {} has landed: its work is in this folder, so leave base out", from.id)));
                            }
                            if from.worktree.is_none() && !task.after.contains(&from.id) {
                                return Err(Refusal::new(Code::WrongState, format!("task {} has no branch to go on from", from.id)));
                            }
                            if !from.status.settled() && !task.after.contains(&from.id) {
                                return Err(Refusal::new(Code::WrongState, format!("task {} is {}: stop it first, or name it in after too", from.id, from.status.as_str())));
                            }
                        }
                        if !task.after.is_empty() && !task.ready(&all) {
                            task.status = Status::Waiting;
                        } else {
                            core::room_for(task.role, &all)?;
                        }
                        let effect = (task.status == Status::Queued).then_some(Effect::Start { generation: 0 });
                        crate::db::tasks::save_with(conn, &task, effect.as_ref()).map_err(|e| Refusal::new(Code::WrongState, e.to_string()))?;
                        Ok(task)
                    })
                    .unwrap_or_else(|| Err(Refusal::new(Code::WrongState, "Baaz's database is not open")))
                })
                .await;
            let task = match made {
                Ok(task) => task,
                Err(refusal) => return asker.answer(Err(refuse(refusal)), &this, cx),
            };
            let mut answer = json!({"task": task.id, "status": task.status.as_str(), "role": task.role.as_str(), "provider": task.provider,
                "note": if task.status == Status::Waiting { "waits for its after tasks; starts by itself" } else { "starting; task_status shows where it stands" }});
            if let Some(effort) = &task.effort {
                answer["effort"] = json!(effort);
            }
            if !task.walk.is_empty() {
                answer["screens"] = json!(baaz_core::walks::matrix(&task.walk).into_iter().map(|want| want.id).collect::<Vec<_>>());
            } else if task.criteria.iter().any(|c| c.proof == Proof::Screen) {
                answer["screens_note"] = json!("a criterion here is proven by a screen, and no walk names one, so nothing will prove it: pass walk, or land it on your own reason");
            }
            if params.get("budget").is_some() && task.budget != asked {
                answer["budget"] = json!({"tokens": task.budget.tokens, "minutes": task.budget.minutes, "note": "the most a task may use here; less than you asked for"});
            }
            if task.status == Status::Queued {
                // Answered once the worker is placed, so the answer says what
                // of this folder's uncommitted work it carries (docs/90 5.1).
                let _ = this.update(cx, |this, cx| this.start_worker_answering(task, mode, root, Some((asker, answer)), cx));
            } else {
                asker.answer(Ok(answer), &this, cx);
            }
        })
        .detach();
    }

    /// Carry out a task's start: place its worker —
    /// a writer in a worktree of its own (made off the UI thread), a reviewer
    /// in the writer's — then open it in the background, send it the task,
    /// mark it running.
    pub(crate) fn start_worker(&mut self, task: Task, mode: aui_protocol::PermissionMode, root: String, cx: &mut Context<Self>) {
        self.start_worker_answering(task, mode, root, None, cx);
    }

    /// [`Self::start_worker`], answering `delegate`'s call (with its prepared
    /// answer) once the worker is placed: a writer's worktree adds what of
    /// the lead's uncommitted work it carries and what it left out. `mode` is
    /// the lead's say now; a setup card can hold the start for hours, so the
    /// worker opens by [`Self::mode_at_open`].
    pub(super) fn start_worker_answering(&mut self, task: Task, mode: aui_protocol::PermissionMode, root: String, pending: Option<(Asker, Value)>, cx: &mut Context<Self>) {
        let Some(provider_id) = crate::providers::ProviderId::parse_known(&task.provider) else {
            if let Some((asker, answer)) = pending {
                asker.answer_in(Ok(answer), self, cx);
            }
            return;
        };
        let project = self.session_list.read(cx).projects.resolve(Some(&root), None).map(|p| p.id.clone());
        let prefix = crate::layout::Layout::get(cx).worktree_branch_prefix();
        let isolated = crate::runtime::state_isolated();
        let model = task.model.clone();
        let lead_open = self.caller_facts(&task.lead_session, cx).is_some();
        cx.spawn(async move |this, cx| {
            let (project_bg, root_bg) = (project.clone(), root.clone());
            let placed = cx
                .background_spawn(async move {
                    let all = with_db(|conn| crate::db::tasks::load_all(conn).unwrap_or_default()).unwrap_or_default();
                    let mut task = task;
                    let placed = match core::place_for(&task, &all, &root_bg) {
                        core::Place::Folder(folder) => {
                            // Plan 101 F10: a reviewer opens on the change itself,
                            // and knows what is asked of it.
                            let opened = (task.role == Role::Reviewer || task.reviews.is_some()).then(|| {
                                let (reading, change) = given_to_read(&task, &all);
                                update_queued(&task, move |current| {
                                    current.inputs.retain(|input| !input.starts_with(UNDER_REVIEW));
                                    current.inputs.extend(change);
                                    current.reading = reading;
                                    None
                                })
                            }).flatten();
                            (opened.unwrap_or(task), folder, None, None)
                        }
                        core::Place::NewWorktree if isolated || !baaz_core::worktrees::in_git_repository(std::path::Path::new(&root_bg)) => {
                            // No git (or a capture): the writer shares the
                            // root, and its verdict will say so.
                            crate::baaz_log!("orchestra: {} works in the root (no worktree here)", task.id);
                            (task, root_bg, None, None)
                        }
                        core::Place::NewWorktree => match cut_writer_worktree(&mut task, &crate::store::support_dir(), std::path::Path::new(&root_bg), project_bg.as_deref(), &prefix) {
                            Ok((worktree, carried)) => {
                                let (path, base, cut, inputs, continues) = (task.worktree.clone(), task.base.clone(), task.cut.clone(), task.inputs.clone(), task.continues.clone());
                                let Some(current) = update_queued(&task, move |current| {
                                    current.worktree = path;
                                    current.base = base;
                                    current.cut = cut;
                                    current.continues = continues;
                                    current.inputs = inputs;
                                    None
                                }) else {
                                    let state = crate::store::support_dir();
                                    let _ = baaz_core::worktrees::one_at_a_time(|| baaz_core::worktrees::release_ended_task(&state, &worktree, &task.id));
                                    return Err((task.lead_session, "The task is no longer available to start.".into(), None));
                                };
                                let folder = worktree.path.to_string_lossy().into_owned();
                                // Plan 101 F3: a setup the person has not
                                // agreed to holds the worker; say so.
                                let agreed = crate::project_run::Declared::Setup.agreed(&worktree.project_root);
                                let held = baaz_core::worktrees::setup_waits(&crate::store::support_dir(), &worktree, agreed.as_deref());
                                let mut carried = carried;
                                if let (Some(command), Some(object)) = (held, carried.as_object_mut()) {
                                    object.insert("waiting_for_you".into(), json!(format!("agree to the project's setup `{}` on the card in your session; the worker starts when they do", command.trim())));
                                }
                                (current, folder, Some(worktree), Some(carried))
                            }
                            Err(why) => {
                                let reason = format!("The writer did not start. Its worktree could not be created: {why}");
                                crate::baaz_log!("orchestra: {}: {reason}", task.id);
                                let lead = task.lead_session.clone();
                                let verdict = json!({"needs_you": reason});
                                let saved = update_queued(&task, move |current| {
                                    let _ = current.move_to(Status::NeedsYou, now());
                                    current.verdict = Some(verdict);
                                    None
                                });
                                return Err((lead, reason, saved));
                            }
                        },
                    };
                    Ok(placed)
                })
                .await;
            let (task, workspace, worktree, carried) = match placed {
                Ok(placed) => placed,
                Err((lead, reason, saved)) => {
                    // One that waited on others has no call to answer: its
                    // lead is woken instead.
                    let untold = saved.clone().filter(|_| pending.is_none());
                    if let Some((asker, mut answer)) = pending {
                        if saved.is_some() {
                            answer["status"] = json!(Status::NeedsYou.as_str());
                            answer["note"] = json!(reason);
                            asker.answer(Ok(answer), &this, cx);
                            // The answer said so: it is not news to the lead.
                            cx.background_spawn(async move { super::reports::note_heard(saved.into_iter().collect()) }).await;
                        } else {
                            asker.answer(Err(refuse(Refusal::new(Code::WrongState, format!("{reason} The task status could not be saved.")))), &this, cx);
                        }
                    }
                    let _ = this.update(cx, |this, cx| {
                        this.refresh_workers(&lead, cx);
                        if let Some(task) = untold {
                            this.task_settled(task, cx);
                        }
                    });
                    return;
                }
            };
            let held = carried.as_ref().and_then(|c| c.get("waiting_for_you")).and_then(Value::as_str).map(str::to_owned);
            // Plan 101 V4: how its screens look before it starts, beside it.
            if worktree.is_some() {
                let _ = this.update(cx, |this, cx| this.walk_before(&task, &root, cx));
            }
            if let Some(step) = &held {
                let (id, step) = (task.id.clone(), step.clone());
                let _ = this.update(cx, |this, _| this.registry.orchestra.waiting_for_you.insert(id, step));
            }
            if let Some((asker, mut answer)) = pending {
                if let Some(step) = &held {
                    answer["status"] = json!("waiting_for_you");
                    answer["waiting_for_you"] = json!(step);
                    answer["note"] = json!("the task waits for the person; end your turn, and call task_status when you next run to see where it stands");
                }
                if let (Some(mut carried), Some(object)) = (carried, answer.as_object_mut()) {
                    if let Some(map) = carried.as_object_mut() {
                        map.remove("waiting_for_you");
                    }
                    object.insert("worktree".into(), carried);
                }
                asker.answer(Ok(answer), &this, cx);
            }
            // Plan 100 §8: the worktree's setup runs to its end first, so the
            // worker never starts on a half-set-up folder; why it did not run
            // stays on the task for its verdict.
            let mut task = task;
            if let Some(worktree) = worktree {
                let lead = task.lead_session.clone();
                let Ok(setup) = this.update(cx, |this, cx| this.setup_before_worker(lead, task.id.clone(), worktree, cx)) else { return };
                let problem = setup.await;
                let id = task.id.clone();
                let _ = this.update(cx, |this, _| this.registry.orchestra.waiting_for_you.remove(&id));
                if let Some(problem) = problem {
                    crate::baaz_log!("orchestra: {}: setup did not run ({problem}); the worker starts without it", task.id);
                    let held = task.clone();
                    match cx.background_spawn(async move { update_queued(&held, move |current| { current.setup_problem = Some(problem); None }) }).await {
                        Some(current) => task = current,
                        None => {
                            crate::baaz_log!("orchestra: {} is no longer queued after its setup; its worker does not open", task.id);
                            let lead = task.lead_session.clone();
                            let _ = this.update(cx, |this, cx| this.refresh_workers(&lead, cx));
                            return;
                        }
                    }
                }
            }
            // What its setup put there is no longer missing.
            if task.inputs.iter().any(|input| worker_work::not_there(input).is_some()) {
                let (held, folder) = (task.clone(), workspace.clone());
                let told = cx.background_spawn(async move { update_queued(&held, move |current| { worker_work::drop_found(&mut current.inputs, std::path::Path::new(&folder)); None }) });
                if let Some(current) = told.await {
                    task = current;
                }
            }
            if !task.proofs.is_empty() {
                let held = task.clone();
                let (folder, lead_root) = (workspace.clone(), this.update(cx, |this, cx| this.session_workspace(&task.lead_session, cx)).unwrap_or_default());
                let run = cx.background_spawn(async move {
                    let given: Vec<String> = held.proofs.iter().map(|command| proof_run(std::path::Path::new(&folder), std::path::Path::new(&lead_root), command)).collect();
                    update_queued(&held, move |current| {
                        current.inputs.retain(|input| !input.starts_with(BAAZ_RAN));
                        current.inputs.extend(given);
                        None
                    })
                });
                match run.await {
                    Some(current) => task = current,
                    None => {
                        crate::baaz_log!("orchestra: {} is no longer queued after its proofs; its reviewer does not open", task.id);
                        let _ = this.update(cx, |this, cx| this.refresh_workers(&task.lead_session, cx));
                        return;
                    }
                }
            }
            // Plan 101 V3: its reviewer finds the work running.
            let Ok(served) = this.update(cx, |this, cx| this.serve_for_review(&task, &workspace, cx)) else { return };
            if let Some(words) = served.await {
                let (held, lead) = (task.clone(), task.lead_session.clone());
                let told = cx.background_spawn(async move {
                    update_queued(&held, move |current| {
                        current.inputs.retain(|input| !input.starts_with(crate::walks::RUNS_AT));
                        current.inputs.push(words);
                        None
                    })
                });
                match told.await {
                    Some(current) => task = current,
                    None => {
                        crate::baaz_log!("orchestra: {} is no longer queued once its work was served; its reviewer does not open", task.id);
                        let _ = this.update(cx, |this, cx| this.refresh_workers(&lead, cx));
                        return;
                    }
                }
            }
            let _ = this.update(cx, move |this, cx| {
                this.run_on_main(cx, move |this, window, cx| {
                    let mode = this.mode_at_open(&task, mode, lead_open, cx);
                    this.open_worker(provider_id, model, mode, project, workspace, move |this, opened, cx| this.worker_opened(task, opened, cx), window, cx);
                });
            });
        })
        .detach();
    }

    /// The mode a worker opens in, by its lead's as it is now: never wider.
    /// `mode` stands only for a lead that was not open when the start began
    /// (a replay at launch); one that closed since leaves the narrowest.
    fn mode_at_open(&self, task: &Task, mode: aui_protocol::PermissionMode, lead_was_open: bool, cx: &gpui::App) -> aui_protocol::PermissionMode {
        match self.caller_facts(&task.lead_session, cx) {
            Some(lead) => worker_mode(task, lead.mode).unwrap_or(aui_protocol::PermissionMode::DenyUnmatched),
            None if lead_was_open => aui_protocol::PermissionMode::DenyUnmatched,
            None => mode,
        }
    }

    pub(crate) fn worker_opened(&mut self, task: Task, opened: Result<String, String>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = opened.clone();
            let current = cx.background_spawn(async move {
                update_queued(&task, move |current| match result {
                    Ok(session) => {
                        current.worker_session = Some(session);
                        let _ = current.move_to(Status::Running, now());
                        None
                    }
                    Err(why) => {
                        crate::baaz_log!("orchestra: worker for {} did not open ({why})", current.id);
                        let _ = current.move_to(Status::NeedsYou, now());
                        current.verdict = Some(json!({"needs_you": format!("the worker did not start: {why}")}));
                        // Its lead is told below, and after a restart too.
                        Some(Effect::Check)
                    }
                })
            }).await;
            let _ = this.update(cx, |this, cx| match (current, opened) {
                (Some(task), Ok(session)) => this.send_worker_brief(task, session, cx),
                (Some(task), Err(_)) => {
                    this.refresh_workers(&task.lead_session, cx);
                    this.settle_stop(task, cx);
                }
                (None, Ok(session)) if !this.registry.orchestra.workers.contains_key(&session) => {
                    // The opener already parked a lane. A cancelled start
                    // must not leave that process waiting for its first turn.
                    if let Some((runtime, _)) = this.registry.take(&session) {
                        runtime.update(cx, |rt, _| rt.shutdown_lane());
                        this.registry.resubscribe(this.active.as_ref(), cx);
                    }
                }
                _ => {}
            });
        })
        .detach();
    }

    fn send_worker_brief(&mut self, task: Task, session: String, cx: &mut Context<Self>) {
        self.registry.orchestra.workers.insert(session.clone(), task.id.clone());
        self.registry.orchestra.agent_opened.insert(session.clone());
        let lead = task.lead_session.clone();
        self.session_list.update(cx, |list, cx| list.set_worker_lead(&session, &lead, cx));
        // docs/90 2.8: its browser readers fall back to its lead's page.
        self.terminal_service.page_tools.set_worker_lead(&session, Some(&lead));
        // docs/90 5.4: the brief is the lead's, drawn as "From your lead".
        let prompt = baaz_core::origin::lead_brief(&task.lead_session, &core::worker_prompt(&task));
        let effort = task.effort.as_deref().and_then(baaz_core::projects::parse_effort);
        if let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), &session, cx) {
            runtime.update(cx, |rt, cx| {
                // docs/90 5.7: the asked effort rides the first send.
                if effort.is_some() {
                    rt.set_effort_for_agent(effort, cx);
                }
                rt.send_or_queue(prompt, cx);
            });
        }
        self.refresh_workers(&lead, cx);
    }

    /// `task_status`: the lead's tasks (or one), each short, with what its
    /// worker is doing now.
    pub(super) fn task_status_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let lead = call.session.clone();
        let one = text(&call.params, "task");
        cx.spawn(async move |this, cx| {
            let tasks = cx.background_spawn(async move { with_db(move |conn| crate::db::tasks::for_lead(conn, &lead).unwrap_or_default()).unwrap_or_default() }).await;
            let tasks: Vec<Task> = tasks.into_iter().filter(|t| one.as_ref().is_none_or(|id| &t.id == id)).collect();
            if let Some(id) = &one {
                if tasks.is_empty() {
                    return call.answer(Err(refuse(Refusal::new(Code::NotFound, format!("no task {id} of yours")))));
                }
            }
            let rows = this
                .update(cx, |this, cx| {
                    tasks
                        .iter()
                        .map(|t| {
                            let mut row = task_summary(t, this.worker_line(t, cx).as_deref());
                            // Plan 101 F3: a step the person must take, named.
                            if let Some(step) = this.registry.orchestra.waiting_for_you.get(&t.id).filter(|_| t.status == Status::Queued) {
                                row["status"] = json!("waiting_for_you");
                                row["waiting_for_you"] = json!(step);
                            }
                            if let Some(waits) = this.registry.orchestra.landing.get(&(t.lead_session.clone(), t.id.clone())) {
                                row["landing"] = json!(waits);
                            }
                            row
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            call.answer(Ok(json!({"tasks": rows})));
            // docs/90 1.8: the lead has read what ended; those workers let go.
            let _ = this.update(cx, |this, cx| this.release_ended_workers(&tasks, cx));
            cx.background_spawn(async move { super::reports::note_heard(tasks) }).await;
        })
        .detach();
    }

    /// What a task's worker shows now: starting (no output yet: a slow
    /// lane is still opening), working, idle, waiting on the person.
    pub(super) fn worker_line(&self, task: &Task, cx: &gpui::App) -> Option<String> {
        let session = task.worker_session.as_deref()?;
        let runtime = self.registry.find_runtime(self.active.as_ref(), session, cx)?;
        let rt = runtime.read(cx);
        Some(match worker_live(rt) {
            WorkerLive::Starting => "starting: no output yet (a lane can take a minute to open); task_wait waits for it".into(),
            WorkerLive::Working => "working".into(),
            WorkerLive::Idle => "idle".into(),
        })
    }

    /// docs/90 5.6: the sessions `leads` were archived; their ended tasks'
    /// worktrees go (branches kept) — [`archive_lead_task_worktrees`], off
    /// the UI thread.
    pub(crate) fn archive_task_worktrees_of(&mut self, leads: Vec<String>, cx: &mut Context<Self>) {
        cx.background_spawn(async move {
            let tasks = with_db(move |conn| leads.iter().flat_map(|lead| crate::db::tasks::for_lead(conn, lead).unwrap_or_default()).collect::<Vec<_>>()).unwrap_or_default();
            archive_lead_task_worktrees(&crate::store::support_dir(), &tasks);
        })
        .detach();
    }

    /// `task_stop`: stop the worker's turn; the task is stopped.
    pub(super) fn task_stop_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let Some(id) = text(&call.params, "task") else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the task"))));
        };
        let lead = call.session.clone();
        cx.spawn(async move |this, cx| {
            let stopped = cx
                .background_spawn(async move {
                    with_db(move |conn| -> Result<Task, Refusal> {
                        let mut task = crate::db::tasks::load(conn, &id).ok().flatten().ok_or_else(|| Refusal::new(Code::NotFound, format!("no task {id}")))?;
                        if task.lead_session != lead {
                            return Err(Refusal::new(Code::NotYours, format!("task {id} is another session's")));
                        }
                        task.move_to(Status::Stopped, now())?;
                        task.lead_told = Some(task.updated_at);
                        crate::db::tasks::save_with(conn, &task, Some(&Effect::Stop)).map_err(|e| Refusal::new(Code::WrongState, e.to_string()))?;
                        Ok(task)
                    })
                    .unwrap_or_else(|| Err(Refusal::new(Code::WrongState, "Baaz's database is not open")))
                })
                .await;
            match stopped {
                Ok(task) => {
                    let _ = this.update(cx, |this, cx| {
                        this.withdraw_task_cards(&task, cx);
                        this.refresh_workers(&task.lead_session, cx);
                        if let Some(runtime) = task.worker_session.as_deref().and_then(|s| this.registry.find_runtime(this.active.as_ref(), s, cx)) {
                            runtime.update(cx, |rt, cx| rt.interrupt(cx));
                        }
                    });
                    call.answer(Ok(json!({"task": task.id, "status": "stopped"})));
                    // docs/90 5.6: once the interrupt has landed, an unused
                    // worktree goes (one with commits waits for the lead's
                    // archive).
                    cx.background_executor().timer(STOP_SETTLE).await;
                    cx.background_spawn(async move { release_task_worktree(&crate::store::support_dir(), &task) }).await;
                }
                Err(refusal) => call.answer(Err(refuse(refusal))),
            }
        })
        .detach();
    }
}

/// How long after `task_stop` an unused worktree is let go (docs/90 5.6):
/// the worker's interrupt lands first, so nothing writes into a folder
/// being removed.
pub(super) const STOP_SETTLE: std::time::Duration = std::time::Duration::from_secs(5);
