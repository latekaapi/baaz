//! Baaz looks at a worker's screens itself (plan 101 V3, V4): it runs the
//! project's agreed preview, opens each declared screen in a page of its own
//! and keeps what it saw ([`baaz_core::walks`]). No model takes part, and
//! nobody's page or terminal is touched.
//!
//! * **When.** "Before" on the lead's folder as a writer's worktree is cut,
//!   beside the worker's start and never holding it; "after" on the worktree
//!   once its report is judged ([`Harness::walk_after`]); and when the lead
//!   asks (`screens_walk`), on its own folder after a land.
//! * **The server** is the project's `run` on ports of its own, in a tab of
//!   the lead's terminal that closes when the walk ends. A command the person
//!   has not agreed to is asked about once, on the lead's card: with "before"
//!   and `screens_walk`. Until they agree, the verdict says why there is no
//!   picture.
//! * **A reviewer** gets the reviewed worktree served for as long as its task
//!   is open or waits for an answer ([`Harness::serve_for_review`]), and its
//!   address in its brief; again whenever it goes on after that server went.
//!   It looks (`browser_navigate`, `browser_emulate`, `browser_measure`) and
//!   never presses: a walk's steps are Baaz's to press.
//! * **One walk at a time**, and one server for each folder under review,
//!   which its reviewers and a walk of it share. A walk waits [`QUEUE`] for
//!   the others at most, then says why it captured nothing.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use baaz_core::tasks::{Code, Proof, Refusal, Status, Task};
use baaz_core::walks::{self as core, Manifest, Opened, Screen, Shot, Side};
use baaz_core::worktrees;
use futures::channel::oneshot;
use gpui::{AppContext as _, AsyncApp, Context, Entity, WeakEntity};
use serde_json::{json, Value};

use crate::app::Harness;
use crate::browser::automation::measure;
use crate::orchestra::{all_tasks, now, refuse, save_task, with_db};
use crate::right_views::{Pushed, ScreensPush};
use crate::project_run::{answers, next, preview_address, substitute, Declared, Next, PREVIEW_EVERY};
use crate::terminal::service::PaneCall;

/// How long a walk waits for the ones before it. With [`LONGEST`], a server
/// that starts slowly and one last capture, it ends before the bridge gives
/// up on `screens_walk` (720 s), unless servers that never answer start first.
const QUEUE: Duration = Duration::from_secs(180);
/// How long one walk may take; what is left then is named as not captured.
const LONGEST: Duration = Duration::from_secs(240);
/// How long one connect may take.
const CONNECT: Duration = Duration::from_millis(250);
/// How often a capture's answer is looked for.
const LOOK: Duration = Duration::from_millis(50);
/// How a reviewer's input that says where the work runs begins.
pub(crate) const RUNS_AT: &str = "The work under review runs at ";
/// The walk's own key among the folders served.
const WALKS: &str = "a walk";
/// How many more looks a port that is taken gets.
const ENDING: u32 = 8;
const CLOSED: &str = "Baaz was closing";

/// Orchestra's part for walks.
#[derive(Default)]
pub(crate) struct Walks {
    /// Held by the walk under way.
    turn: Arc<futures::lock::Mutex<()>>,
    /// Held while a server starts: two reviewers of one writer find the one
    /// server, and what answers at a port two folders name is the folder's
    /// that was started.
    starting: Arc<futures::lock::Mutex<()>>,
    /// The folders served, by the reviewer's task id and for the walk under
    /// way by [`WALKS`]. A reviewer's entry goes when that task is over ([`Harness::stop_served`], from
    /// every refresh of its lead's Workers block) or its lead leaves the list
    /// ([`Harness::forget_session_messages`]); the server goes with the last
    /// entry on it.
    served: HashMap<String, Served>,
    /// The leads whose person said no to a command, until Baaz quits: no
    /// later writer asks again. `screens_walk` does, since it is asked for.
    refused: HashSet<(String, String)>,
}

impl Walks {
    /// The server started for `folder`, if somebody still looks at it.
    fn at(&self, folder: &Path) -> Option<Served> {
        self.served.values().find(|served| served.folder == folder).cloned()
    }

    #[cfg(test)]
    pub(crate) fn serves(&self, task: &str) -> bool {
        self.served.contains_key(task)
    }
}

/// A project served for Baaz to look at.
#[derive(Clone)]
pub(crate) struct Served {
    lead: String,
    folder: PathBuf,
    /// Its address, with no `/` at the end.
    url: String,
    /// The Run and its tab; none for a test's.
    run: Option<(u64, String)>,
}

/// How a folder's project is run, as its file declares it.
#[derive(Clone)]
struct Runs {
    project: PathBuf,
    command: String,
    preview: String,
}

impl Runs {
    /// The one `folder` declares, or why Baaz cannot run it. Blocking.
    fn of(folder: &Path) -> Result<Self, String> {
        #[cfg(test)]
        if let Some(preview) = seam::site(folder) {
            return Ok(Self { project: folder.to_path_buf(), command: String::new(), preview });
        }
        let config = baaz_core::project::read_for(folder);
        let (Some(command), Some(preview)) = (config.run, config.preview_url) else {
            return Err(format!("{} declares no run with a preview_url, so Baaz has no app to open", worktrees::PROJECT_FILE));
        };
        if provider::shell_guard::refuses_owner_config(&command) {
            return Err(format!("the project's run (`{command}`) changes this Mac's own setup, so Baaz does not run it"));
        }
        let project = worktrees::by_path(&crate::store::support_dir(), folder).map_or_else(|| folder.to_path_buf(), |worktree| worktree.project_root);
        Ok(Self { project, command, preview })
    }

    /// Whether the person agreed to it. Blocking.
    fn agreed(&self) -> bool {
        self.command.is_empty() || Declared::Run.agreed(&self.project).as_ref() == Some(&self.command)
    }

    fn not_agreed(&self) -> String {
        format!("the person has not agreed to run `{}` yet", self.command)
    }
}

/// The captures under way: what a walk needs of whose folder.
#[derive(Clone)]
struct Walk {
    task: String,
    lead: String,
    folder: PathBuf,
    screens: Vec<Screen>,
    /// Put the project's run to the person when they have not agreed to it.
    ask: bool,
    /// It is of the folder as it stands now: one that has other commits once
    /// its turn comes is not captured.
    as_it_is: bool,
}

type Walked = (Manifest, Vec<(String, Vec<u8>)>);

fn head_of(folder: &Path) -> Option<String> {
    let tip = baaz_core::git_ops::run_git_large(folder, &["rev-parse", "HEAD"], Duration::from_secs(20)).ok()?;
    Some(tip.trim().to_owned()).filter(|tip| !tip.is_empty())
}

/// Whether `folder` holds more than its commit, or nobody can say. Blocking.
fn dirty(folder: &Path) -> bool {
    !baaz_core::git_ops::run_git_large(folder, &["status", "--porcelain", "--untracked-files=normal"], Duration::from_secs(20)).is_ok_and(|out| out.trim().is_empty())
}

/// Keep what a walk of `folder` saw, unless an earlier one saw more of the
/// same commit ([`Manifest::gives_way_to`]), and the pairs in one picture once
/// both sides (or the after alone) are there: what stands now, and that
/// picture. Blocking.
fn keep(task: &str, side: Side, walked: &Walked, folder: &Path) -> (Manifest, Option<PathBuf>) {
    let state = crate::store::support_dir();
    let head = head_of(folder);
    if let Some(had) = core::load(&state, task, side).filter(|had| walked.0.gives_way_to(had, head.as_deref())) {
        return (had, core::contact_sheet(&state, task).filter(|sheet| sheet.is_file()));
    }
    (walked.0.clone(), keep_new(&state, task, side, walked))
}

/// The keeping itself: the pairs' picture, when one could be made.
fn keep_new(state: &Path, task: &str, side: Side, walked: &Walked) -> Option<PathBuf> {
    if let Err(why) = core::keep(state, task, side, &walked.0, &walked.1) {
        crate::baaz_log!("walks: {task}'s {} captures were not kept ({why})", side.as_str());
        return None;
    }
    let after = core::load(state, task, Side::After).filter(|after| after.captured() > 0)?;
    let rows: Vec<_> = after.shots.iter().map(|shot| (core::picture(state, task, Side::Before, &shot.id), core::picture(state, task, Side::After, &shot.id))).collect();
    let sheet = core::contact_sheet(state, task)?;
    measure::contact_sheet(&rows, &sheet).inspect_err(|why| crate::baaz_log!("walks: no contact sheet for {task} ({why})")).ok()?;
    Some(sheet)
}

/// One of a task's screens as the pane shows it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Pair {
    pub title: String,
    /// Who opened it, and what was measured there.
    pub words: String,
    pub before: Option<Picture>,
    pub after: Option<Picture>,
}

/// A capture's file, with its width and height.
pub(crate) type Picture = (PathBuf, (u32, u32));

/// `file` as the pane draws it. Blocking.
fn drawn(file: PathBuf) -> Option<Picture> {
    let size = crate::right_views::image_size(&file)?;
    Some((file, size))
}

/// The title of task `id` and its screens; `None` with none. Blocking.
fn screens_of(id: &str) -> Option<(String, Vec<Pair>)> {
    let all = all_tasks();
    let task = all.iter().find(|task| task.id == id)?;
    let pairs = pairs(task, &all, &crate::store::support_dir());
    (!pairs.is_empty()).then(|| (task.title.clone(), pairs))
}

/// `task`'s screens, before and after, for the pane. Blocking.
pub(crate) fn pairs(task: &Task, all: &[Task], state: &Path) -> Vec<Pair> {
    core::looked(task, all)
        .into_iter()
        .map(|looked| {
            let words = [looked.words(), looked.found.clone()].into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" · ");
            let of = |side| core::picture(state, &task.id, side, &looked.id).and_then(drawn);
            Pair { words, before: of(Side::Before), after: of(Side::After), title: looked.title }
        })
        .collect()
}

impl Harness {
    /// Where `runs` would answer: its port and its address, with no `/` at
    /// the end.
    fn address_for(&mut self, runs: &Runs, cx: &mut Context<Self>) -> Result<(u16, String), String> {
        let host = self.terminal_host(cx);
        let port = worktrees::run_port_block(&host.read(cx).run_port_blocks(), worktrees::port_free).ok_or("every port block is taken")?;
        let url = substitute(&runs.preview, port).trim_end_matches('/').to_owned();
        preview_address(&url).filter(|_| crate::browser::automation::policy::is_local(&url)).ok_or_else(|| format!("its preview_url ({url}) is not on this Mac"))?;
        Ok((port, url))
    }

    /// Start `runs` in `folder`, at `url`, for Baaz to look at.
    fn start_served(&mut self, runs: &Runs, lead: &str, key: &str, folder: &Path, (port, url): (u16, String), cx: &mut Context<Self>) -> Served {
        let host = self.terminal_host(cx);
        let mut env = worktrees::plain_env(&runs.project, port);
        env.push(("BAAZ_WORKTREE_PATH".to_owned(), folder.to_string_lossy().into_owned()));
        let root = self.terminal_service.session_root(lead).unwrap_or_else(|| PathBuf::from(self.session_workspace(lead, cx)));
        let id = host.update(cx, |host, cx| {
            let was = host.active_for(&root).map(|tab| tab.id.clone());
            let tab = host.open_run_tab(&root, folder, "Baaz's captures".to_owned(), Some(lead.to_owned()), env, Some(port), cx);
            // The person's own tab stays in front.
            if let Some(was) = was {
                host.activate(&was, cx);
            }
            if let Some(session) = host.get(&tab).map(|tab| tab.session.clone()) {
                session.update(cx, |session, _| {
                    session.paste(&runs.command);
                    session.write(b"\r");
                });
            }
            (host.record_run(key, &runs.command, &tab, 0, true, cx), tab)
        });
        crate::baaz_log!("walks: `{}` for {key} on port {port}", runs.command);
        Served { lead: lead.to_owned(), folder: folder.to_path_buf(), url, run: Some(id) }
    }

    /// The server that runs for `folder`. One that ended, or whose tab was
    /// closed, is nobody's any more, and the reviewers at work on it get
    /// another.
    fn served_at(&mut self, folder: &Path, cx: &mut Context<Self>) -> Option<Served> {
        let served = self.registry.orchestra.walks.at(folder)?;
        let runs = served.run.as_ref().is_none_or(|(run, _)| self.terminal_host(cx).read(cx).tasks.run_state(*run).is_some_and(|(state, _)| state.running()));
        if runs {
            return Some(served);
        }
        let all = &mut self.registry.orchestra.walks.served;
        let had: Vec<String> = all.iter().filter(|(_, one)| one.folder == folder).map(|(id, _)| id.clone()).collect();
        had.iter().for_each(|id| drop(all.remove(id)));
        self.end_served(served, cx);
        cx.spawn(async move |this, cx| {
            let tasks = cx.background_spawn(async move { all_tasks() }).await;
            let _ = this.update(cx, |this, cx| tasks.iter().filter(|task| task.status == Status::Running && had.contains(&task.id)).for_each(|task| this.serve_again(task, cx)));
        })
        .detach();
        None
    }

    /// `key` looks no more: its server ends with the last that does.
    fn let_go(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(served) = self.registry.orchestra.walks.served.remove(key) else { return };
        if self.registry.orchestra.walks.at(&served.folder).is_none() {
            self.end_served(served, cx);
        }
    }

    fn end_served(&mut self, served: Served, cx: &mut Context<Self>) {
        let Some((run, tab)) = served.run else { return };
        self.terminal_host(cx).update(cx, |host, cx| {
            if let Err(why) = host.stop_task(run, cx) {
                crate::baaz_log!("walks: run {run} was not stopped ({why})");
            }
            host.close(&tab, cx);
        });
    }

    /// Of `lead`'s served worktrees, let go of those whose review is not
    /// open any more, by its `tasks`.
    pub(crate) fn stop_served(&mut self, lead: &str, tasks: &[Task], cx: &mut Context<Self>) {
        // One that asked goes on once it is answered.
        let open = |id: &str| tasks.iter().any(|task| task.id == id && (!task.status.settled() || (task.status == Status::NeedsYou && task.question.is_some())));
        let served = self.registry.orchestra.walks.served.iter();
        let over: Vec<String> = served.filter(|(id, served)| served.lead == lead && *id != WALKS && !open(id)).map(|(id, _)| id.clone()).collect();
        over.iter().for_each(|id| self.let_go(id, cx));
    }

    /// Run `walk` once no other does. What it could not do is in the
    /// manifest it answers, never an error.
    fn walk(&mut self, walk: Walk, cx: &mut Context<Self>) -> gpui::Task<Walked> {
        let turn = self.registry.orchestra.walks.turn.clone();
        cx.spawn(async move |this, cx| {
            let none = |commit, why: String| {
                crate::baaz_log!("walks: {} captured nothing ({why})", walk.task);
                (Manifest::none(&walk.screens, commit, now(), &why), Vec::new())
            };
            let stands = |cx: &mut AsyncApp| {
                let folder = walk.folder.clone();
                cx.background_spawn(async move { (head_of(&folder), dirty(&folder)) })
            };
            let (asked_at, _) = stands(cx).await;
            let runs = match agreed_run(&this, &walk.folder, &walk.lead, walk.ask, cx).await {
                Ok(runs) => runs,
                Err(why) => return none(None, why),
            };
            let waited = cx.background_executor().timer(QUEUE);
            let futures::future::Either::Left((_turn, _)) = futures::future::select(turn.lock(), waited).await else {
                return none(None, format!("other tasks' screens were still being captured after {} minutes", QUEUE.as_secs() / 60));
            };
            let (commit, more) = stands(cx).await;
            if walk.as_it_is && commit != asked_at {
                return none(None, "the folder had moved on before Baaz could look".into());
            }
            let url = match serve(&this, Ok(runs), &walk.lead, WALKS, &walk.folder, cx).await {
                Ok(url) => url,
                Err(why) => return none(commit, why),
            };
            let captured = capture(&this, &walk.screens, &url, cx).await;
            let _ = this.update(cx, |this, cx| this.let_go(WALKS, cx));
            let (then, later) = stands(cx).await;
            match captured {
                Ok((mut shots, pictures)) => {
                    let loose = if then != commit {
                        Some("the folder got a new commit while Baaz looked")
                    } else {
                        (more || later).then_some("the folder had uncommitted changes too")
                    };
                    shots.iter_mut().filter(|shot| shot.problem.is_none()).for_each(|shot| shot.loose = loose.map(str::to_owned));
                    (Manifest { commit: commit.filter(|_| loose.is_none()), at: now(), problem: None, shots }, pictures)
                }
                Err(why) => none(commit, why),
            }
        })
    }

    /// "Before": `task`'s screens in its lead's folder, as its worktree was
    /// cut from it. Nothing waits for it.
    pub(crate) fn walk_before(&mut self, task: &Task, root: &str, cx: &mut Context<Self>) {
        if task.walk.is_empty() {
            return;
        }
        let (id, folder) = (task.id.clone(), PathBuf::from(root));
        // One that goes on from other work never stood in this folder.
        let walked = if task.continues.is_some() {
            gpui::Task::ready((Manifest::none(&task.walk, None, now(), "it goes on from earlier work, not from its lead's folder"), Vec::new()))
        } else {
            self.walk(Walk { task: id.clone(), lead: task.lead_session.clone(), folder: root.into(), screens: task.walk.clone(), ask: true, as_it_is: true }, cx)
        };
        cx.spawn(async move |_, cx| {
            let walked = walked.await;
            cx.background_spawn(async move { keep(&id, Side::Before, &walked, &folder) }).await;
        })
        .detach();
    }

    /// "After": `task`, just judged, with what its screens look like now in
    /// its verdict.
    pub(crate) fn walk_after(&mut self, task: Task, cx: &mut Context<Self>) -> gpui::Task<Task> {
        let committed = task.verdict.as_ref().is_some_and(|verdict| verdict["commits"] != 0);
        let Some(folder) = task.worktree.clone().filter(|_| committed && task.role.writes() && !task.walk.is_empty()) else { return gpui::Task::ready(task) };
        let folder = PathBuf::from(folder);
        let walked = self.walk(Walk { task: task.id.clone(), lead: task.lead_session.clone(), folder: folder.clone(), screens: task.walk.clone(), ask: false, as_it_is: false }, cx);
        cx.spawn(async move |_, cx| {
            let walked = walked.await;
            cx.background_spawn(async move {
                let mut task = task;
                let (stands, sheet) = keep(&task.id, Side::After, &walked, &folder);
                if let Some(verdict) = task.verdict.as_mut() {
                    verdict["screens"] = core::verdict(&stands, sheet.as_deref());
                }
                task
            })
            .await
        })
    }

    /// `screens_walk`: the lead's own look, at a landed task in its folder,
    /// else at the task's worktree.
    pub(crate) fn screens_walk_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let bad = |why: String| Err(refuse(Refusal::new(Code::BadArgument, why)));
        let Some(id) = call.params["task"].as_str().map(str::to_owned) else { return call.answer(bad("name the task".into())) };
        let screens = match core::read(&call.params["walk"]) {
            Ok(screens) => screens,
            Err(why) => return call.answer(bad(why)),
        };
        cx.spawn(async move |this, cx| {
            let (lead, root) = (call.session.clone(), call.root.clone());
            let found = cx.background_spawn(async move { to_walk(&id, &lead, root, screens) }).await;
            let (walk, side) = match found {
                Ok(found) => found,
                Err(refusal) => return call.answer(Err(refuse(refusal))),
            };
            // The person's yes may take hours: the call never waits for it.
            let folder = walk.folder.clone();
            let waits = cx.background_spawn(async move { Runs::of(&folder).ok().filter(|runs| !runs.agreed()) }).await;
            if let Some(runs) = waits {
                let _ = this.update(cx, |this, cx| this.ask_declared(call.session.clone(), Declared::Run, runs.project.clone(), runs.command.clone(), cx).detach());
                return call.answer(Ok(json!({"waiting_for_you": format!("agree to run `{}` on the card in your session", runs.command), "note": "Nothing was captured yet. Tell the person, end your turn, and call screens_walk again once they have agreed."})));
            }
            let Ok(walked) = this.update(cx, |this, cx| this.walk(walk.clone(), cx)) else { return };
            let walked = walked.await;
            let (task, seen) = (walk.task.clone(), walked.0.clone());
            let folder = walk.folder.clone();
            let sheet = cx.background_spawn(async move {
                let (stands, sheet) = keep(&task, side, &walked, &folder);
                if side == Side::After {
                    note_screens(task, stands, sheet.clone());
                }
                sheet.filter(|_| side == Side::After)
            });
            let mut answer = core::verdict(&seen, sheet.await.as_deref());
            answer["side"] = json!(side.as_str());
            answer["folder"] = json!(walk.folder);
            call.answer(Ok(answer));
            let _ = this.update(cx, |this, cx| this.refresh_workers(&walk.lead, cx));
        })
        .detach();
    }

    /// `screens_open`: one capture as a picture; a reviewer's look at the
    /// after is kept on its task.
    pub(crate) fn screens_open_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (session, params) = (call.session.clone(), call.params.clone());
            let opened = cx.background_spawn(async move { open_capture(&session, &params) }).await;
            let lead = opened.as_ref().ok().and_then(|(_, lead)| lead.clone());
            call.answer(opened.map(|(answer, _)| answer));
            if let Some(lead) = lead {
                let _ = this.update(cx, |this, cx| this.refresh_workers(&lead, cx));
            }
        })
        .detach();
    }

    /// Plan 101 V3: serve `workspace`, the worktree `task` reviews, while its
    /// review is open, when that work shows on screen. What its reviewer is
    /// told of it; `None` when there is nothing to look at.
    pub(crate) fn serve_for_review(&mut self, task: &Task, workspace: &str, cx: &mut Context<Self>) -> gpui::Task<Option<String>> {
        if task.role.writes() || (task.reviews.is_none() && task.after.is_empty()) {
            return gpui::Task::ready(None);
        }
        let reviewer = task.clone();
        let (id, lead, folder) = (task.id.clone(), task.lead_session.clone(), PathBuf::from(workspace));
        cx.spawn(async move |this, cx| {
            let shows = cx.background_spawn(async move { baaz_core::tasks::followed(&reviewer, &all_tasks()).cloned() }).await;
            let shows = shows.is_some_and(|writer| !writer.walk.is_empty() || writer.criteria.iter().any(|c| c.proof == Proof::Screen));
            if !shows {
                return None;
            }
            let runs = agreed_run(&this, &folder, &lead, false, cx).await;
            Some(match serve(&this, runs, &lead, &id, &folder, cx).await {
                Ok(url) => format!("{RUNS_AT}{url} until you report. Open it with browser_navigate, set the width with browser_emulate, and read its layout with browser_measure."),
                Err(why) => format!("{RUNS_AT}no address: {why}. Say in not_checked what you could not see."),
            })
        })
    }

    /// `task` goes on with a review whose server went with its last stop,
    /// with Baaz or by itself: serve its work again, and tell its worker where.
    pub(crate) fn serve_again(&mut self, task: &Task, cx: &mut Context<Self>) {
        let Some(worker) = task.worker_session.clone() else { return };
        if let Some(folder) = self.registry.orchestra.walks.served.get(&task.id).map(|served| served.folder.clone()) {
            return drop(self.served_at(&folder, cx));
        }
        let workspace = self.session_workspace(&worker, cx);
        let served = self.serve_for_review(task, &workspace, cx);
        let (id, lead) = (task.id.clone(), task.lead_session.clone());
        cx.spawn(async move |this, cx| {
            let Some(words) = served.await else { return };
            let said = words.clone();
            let tell = cx.background_spawn(async move { with_db(move |conn| to_say(conn, &id, said)).unwrap_or(false) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &worker, cx).filter(|_| tell) {
                    runtime.update(cx, |rt, cx| rt.send_or_queue(baaz_core::origin::from_baaz(&words), cx));
                }
                this.refresh_workers(&lead, cx);
            });
        })
        .detach();
    }

    /// A task's screens, before and after, in the pane: over Files, as an
    /// image is ([`Harness::show_image`]).
    pub(crate) fn show_screens(&mut self, task: &str, cx: &mut Context<Self>) {
        let id = task.to_owned();
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { screens_of(&id) }).await;
            let _ = this.update(cx, |this, cx| match found {
                Some((title, pairs)) => this.push_screens(title, pairs, cx),
                None => {
                    this.overlays.update(cx, |overlays, cx| overlays.toast("No screens to show", "Baaz has no captures of this task.", cx));
                }
            });
        })
        .detach();
    }

    pub(crate) fn push_screens(&mut self, title: String, pairs: Vec<Pair>, cx: &mut Context<Self>) {
        // A later walk writes the same names: read them again.
        for (path, _) in pairs.iter().flat_map(|pair| [&pair.before, &pair.after]).flatten() {
            gpui::ImageSource::from(path.clone()).remove_asset(cx);
        }
        self.open_right_on(crate::layout::RightKind::Files, cx);
        self.push_right_view(Pushed::Screens(ScreensPush { title, pairs: Arc::new(pairs), open: None }), cx);
    }

    /// `pane_show` of a task's screens: shown only when it has any.
    pub(crate) fn show_screens_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let (id, session) = (call.params["task"].as_str().unwrap_or_default().trim().to_owned(), call.session.clone());
        cx.spawn(async move |this, cx| {
            let there = cx.background_spawn(async move {
                let all = all_tasks();
                crate::orchestra::read_by(&all, &id, &session)?;
                screens_of(&id).map(|_| ()).ok_or_else(|| format!("Baaz has no captures of task {id}: its work named no walk, or it has not reported yet"))
            });
            let there = there.await;
            let _ = this.update(cx, |this, cx| {
                let shown = there.and_then(|()| this.pane_show(&call.session, &call.root, &call.params, cx));
                call.answer(shown);
            });
        })
        .detach();
    }

    /// `screens-fixture:<folder>`: a task's screens in the pane, from the
    /// pictures `<folder>` has: `before-<shot>.png`, `after-<shot>.png`.
    #[cfg(feature = "probe")]
    pub(crate) fn step_screens_fixture(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let folder = PathBuf::from(rest.trim());
        let pair = |shot: &str, title: &str, words: &str| {
            let of = |side: &str| Some(folder.join(format!("{side}-{shot}.png"))).filter(|file| file.is_file()).and_then(drawn);
            Pair { title: title.to_owned(), words: words.to_owned(), before: of("before"), after: of("after") }
        };
        let pairs = vec![
            pair("trip-sheet-1280", "Trip sheet at 1280 px", "opened by Review them"),
            pair("trip-sheet-390", "Trip sheet at 390 px", "no reviewer opened it \u{b7} 14 px wider than the window"),
            pair("menu-390", "Menu at 390 px", "not captured (no control is named \"Open menu\")"),
        ];
        if pairs[0].after.is_none() {
            return Err(format!("screens-fixture: {} has no after-trip-sheet-1280.png", folder.display()));
        }
        self.push_screens("Calm the trip sheet".to_owned(), pairs, cx);
        Ok(())
    }

    /// Baaz's own page, which no session holds and nobody sees, in the
    /// sessions' profile.
    fn walk_page(&mut self, cx: &mut Context<Self>) -> oneshot::Receiver<Entity<aui_webview::WebviewState>> {
        let (made, page) = oneshot::channel();
        #[cfg(test)]
        if seam::on() {
            let _ = made.send(cx.new(|cx| aui_webview::WebviewState::new(Box::new(seam::page()), cx)));
            return page;
        }
        self.run_on_main(cx, move |this, window, cx| {
            let page = this.hidden_page(window, cx);
            let _ = made.send(page);
        });
        page
    }
}

/// How `folder`'s project runs, once the person has agreed to it: asked on
/// `lead`'s card with `ask`.
async fn agreed_run(this: &WeakEntity<Harness>, folder: &Path, lead: &str, ask: bool, cx: &mut AsyncApp) -> Result<Runs, String> {
    let folder = folder.to_path_buf();
    let (runs, agreed) = cx.background_spawn(async move { Runs::of(&folder).map(|runs| { let agreed = runs.agreed(); (runs, agreed) }) }).await?;
    if agreed {
        return Ok(runs);
    }
    let key = (lead.to_owned(), runs.command.clone());
    let refused = this.update(cx, |this, _| this.registry.orchestra.walks.refused.contains(&key)).map_err(|_| CLOSED)?;
    if !ask || refused {
        return Err(runs.not_agreed());
    }
    let asked = this.update(cx, |this, cx| this.ask_declared(lead.to_owned(), Declared::Run, runs.project.clone(), runs.command.clone(), cx)).map_err(|_| CLOSED)?;
    match asked.await {
        Ok(()) => Ok(runs),
        Err(why) => {
            // With the lead closed no card went up: that is no answer.
            let shown = this.update(cx, |this, cx| this.registry.find_runtime(this.active.as_ref(), lead, cx).is_some()).unwrap_or(false);
            if why.is_none() && shown {
                let _ = this.update(cx, |this, _| this.registry.orchestra.walks.refused.insert(key));
            }
            Err(why.unwrap_or_else(|| runs.not_agreed()))
        }
    }
}

/// The address `folder` is served at for `key`: by the server it has, else by
/// `runs` started there.
async fn serve(this: &WeakEntity<Harness>, runs: Result<Runs, String>, lead: &str, key: &str, folder: &Path, cx: &mut AsyncApp) -> Result<String, String> {
    let starting = this.update(cx, |this, _| this.registry.orchestra.walks.starting.clone()).map_err(|_| CLOSED)?;
    let _starting = starting.lock().await;
    let served = match this.update(cx, |this, cx| this.served_at(folder, cx)).map_err(|_| CLOSED)? {
        Some(served) => served,
        None => start(this, &runs?, lead, key, folder, cx).await?,
    };
    let url = served.url.clone();
    let served = Served { lead: lead.to_owned(), ..served };
    this.update(cx, |this, _| this.registry.orchestra.walks.served.insert(key.to_owned(), served)).map_err(|_| CLOSED)?;
    Ok(url)
}

/// Whether something answers at `url`.
async fn answered(url: &str, cx: &mut AsyncApp) -> bool {
    let address = preview_address(url);
    cx.background_spawn(async move { address.is_some_and(|(host, port)| answers(&host, port, CONNECT)) }).await
}

/// Start `runs` in `folder` and wait until it answers.
async fn start(this: &WeakEntity<Harness>, runs: &Runs, lead: &str, key: &str, folder: &Path, cx: &mut AsyncApp) -> Result<Served, String> {
    // A test's, which nothing runs.
    if runs.command.is_empty() {
        return Ok(Served { lead: lead.to_owned(), folder: folder.to_path_buf(), url: runs.preview.clone(), run: None });
    }
    let (port, url) = this.update(cx, |this, cx| this.address_for(runs, cx)).map_err(|_| CLOSED)??;
    // One that names a port of its own may be the person's own copy; the
    // last one of Baaz's takes a moment to end.
    let mut taken = answered(&url, cx).await;
    for _ in 0..ENDING {
        if !taken {
            break;
        }
        cx.background_executor().timer(PREVIEW_EVERY).await;
        taken = answered(&url, cx).await;
    }
    if taken {
        return Err(format!("something else already runs at {url}; with $BAAZ_PORT in run and preview_url, Baaz's copy gets a port of its own"));
    }
    let served = this.update(cx, |this, cx| this.start_served(runs, lead, &format!("screens:{key}"), folder, (port, url), cx)).map_err(|_| CLOSED)?;
    let Some((run, _)) = served.run.clone() else { return Ok(served) };
    let started = Instant::now();
    let why = loop {
        let answered = answered(&served.url, cx).await;
        let state: Option<(_, _)> = this.update(cx, |this, cx| this.terminal_host(cx).read(cx).tasks.run_state(run)).map_err(|_| CLOSED)?;
        // Once it has ended, what answers there is not it.
        let runs_on = state.is_some_and(|(state, _)| state.running());
        match next(answered && runs_on, state, started.elapsed()) {
            Next::Open => return Ok(served),
            Next::Wait => cx.background_executor().timer(PREVIEW_EVERY).await,
            Next::GiveUp => break format!("`{}` ran, and nothing answered at {} in {} s", runs.command, served.url, crate::project_run::PREVIEW_GIVE_UP.as_secs()),
            Next::RunEnded | Next::Gone => break format!("`{}` ended before {} answered", runs.command, served.url),
        }
    };
    let _ = this.update(cx, |this, cx| this.end_served(served, cx));
    Err(why)
}

/// Every capture of `screens` at `url`, in a page of Baaz's own.
async fn capture(this: &WeakEntity<Harness>, screens: &[Screen], url: &str, cx: &mut AsyncApp) -> Result<(Vec<Shot>, Vec<(String, Vec<u8>)>), String> {
    let page = this.update(cx, |this, cx| this.walk_page(cx)).map_err(|_| CLOSED)?;
    let page = page.await.map_err(|_| "Baaz's window is closed")?;
    let started = Instant::now();
    let (mut shots, mut pictures) = (Vec::new(), Vec::new());
    for want in core::matrix(screens) {
        let late = (started.elapsed() > LONGEST).then(|| format!("the walk took more than {} minutes", LONGEST.as_secs() / 60));
        if let Some(why) = want.unfit.clone().or(late) {
            shots.push(Shot::missing(&want, why));
            continue;
        }
        let asked = measure::Capture { url: format!("{url}{}", want.path), width: want.width, steps: want.steps.clone() };
        let answer = this.update(cx, |this, _| this.terminal_service.run_on_page(page.clone(), asked)).map_err(|_| CLOSED)?;
        let answer = loop {
            match answer.try_recv() {
                Ok(text) => break text,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break String::new(),
                Err(std::sync::mpsc::TryRecvError::Empty) => cx.background_executor().timer(LOOK).await,
            }
        };
        let read = move || {
            let answer = serde_json::from_str::<Value>(&answer).unwrap_or_default();
            let png = answer["result"]["image_base64"].as_str().and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok());
            (answer, png)
        };
        let (answer, png) = cx.background_spawn(async move { read() }).await;
        let result = &answer["result"];
        let Some(png) = png else {
            shots.push(Shot::missing(&want, answer["error"]["error"].as_str().unwrap_or("the page did not answer")));
            continue;
        };
        pictures.push((want.id.clone(), png));
        let errors = result["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        shots.push(Shot {
            id: want.id,
            name: want.name,
            width: want.width,
            url: result["url"].as_str().unwrap_or_default().to_owned(),
            problem: None,
            cut: result["cut"].as_u64().map(|at| at as u32),
            loose: None,
            errors,
            facts: result["facts"].clone(),
        });
    }
    let _ = this.update(cx, |this, _| this.terminal_service.page_tools.forget_page(&page));
    Ok((shots, pictures))
}

/// What `screens_walk` walks for `id`, and as which side. Blocking.
fn to_walk(id: &str, lead: &str, root: PathBuf, screens: Vec<Screen>) -> Result<(Walk, Side), Refusal> {
    let key = id.to_owned();
    let task = with_db(move |conn| crate::db::tasks::load(conn, &key).ok().flatten()).flatten().ok_or_else(|| Refusal::new(Code::NotFound, format!("no task {id}")))?;
    if task.lead_session != lead {
        return Err(Refusal::new(Code::NotYours, format!("task {id} is another session's")));
    }
    if !task.role.writes() {
        return Err(Refusal::new(Code::BadArgument, format!("task {id} is a {}'s and changed no screen: name the writer's", task.role.as_str())));
    }
    let own = screens.is_empty();
    let screens = if own { task.walk.clone() } else { screens };
    if screens.is_empty() {
        return Err(Refusal::new(Code::BadArgument, "that task names no screens: pass walk"));
    }
    if !task.status.settled() {
        return Err(Refusal::new(Code::WrongState, format!("task {id} is {}: Baaz captures its screens when it reports", task.status.as_str())));
    }
    let worktree = task.worktree.clone().map(PathBuf::from).filter(|dir| task.status != Status::Landed && dir.is_dir());
    if let Some(dir) = &worktree {
        // What its verdict and its reviewers go by is its own walk, of the
        // commit judged.
        if !own && !task.walk.is_empty() {
            return Err(Refusal::new(Code::BadArgument, "that task names its own screens: leave walk out until it has landed"));
        }
        if task.judged().and_then(|verdict| verdict["tip"].as_str().map(str::to_owned)).is_some_and(|tip| head_of(dir).is_some_and(|head| head != tip)) {
            return Err(Refusal::new(Code::WrongState, format!("task {id} has commits newer than the ones judged: its screens are captured when it reports again")));
        }
    }
    let side = if worktree.is_some() { Side::After } else { Side::Landed };
    Ok((Walk { task: task.id, lead: lead.to_owned(), folder: worktree.unwrap_or(root), screens, ask: false, as_it_is: false }, side))
}

/// Whether reviewer `id` is to hear `words`, on where the work runs now; its
/// row has them from then on. One that is over hears nothing, and one that knows
/// it has no address is not told again. Blocking.
pub(crate) fn to_say(conn: &mut crate::db::Connection, id: &str, words: String) -> bool {
    let Some(mut task) = crate::db::tasks::load(conn, id).ok().flatten().filter(|task| task.status == Status::Running) else { return false };
    let none = format!("{RUNS_AT}no address");
    if words.starts_with(&none) && task.inputs.iter().any(|input| input.starts_with(&none)) {
        return false;
    }
    task.inputs.retain(|input| !input.starts_with(RUNS_AT));
    task.inputs.push(words);
    save_task(conn, &task);
    true
}

/// A walk the lead asked for of work already judged: in its verdict, when it
/// is that very work or no commit alone. Blocking.
fn note_screens(id: String, seen: Manifest, sheet: Option<PathBuf>) {
    with_db(move |conn| {
        let Some(mut task) = crate::db::tasks::load(conn, &id).ok().flatten() else { return };
        let Some(verdict) = task.judged_mut().filter(|verdict| seen.commit.is_none() || verdict["tip"].as_str() == seen.commit.as_deref()) else { return };
        verdict["screens"] = core::verdict(&seen, sheet.as_deref());
        save_task(conn, &task);
    });
}

/// `screens_open`'s answer for `session`, and the lead whose screen shows a
/// look that was kept. Blocking.
fn open_capture(session: &str, params: &Value) -> Result<(Value, Option<String>), String> {
    let id = params["task"].as_str().ok_or("name the writer's task")?;
    let side = Side::parse(params["side"].as_str())?;
    let all = all_tasks();
    let task = crate::orchestra::read_by(&all, id, session)?;
    let state = crate::store::support_dir();
    let kept = core::load(&state, id, side).ok_or_else(|| format!("Baaz has no {} captures of task {id}", side.as_str()))?;
    let listed: Vec<Value> = kept.shots.iter().map(|shot| json!({"shot": shot.id, "title": shot.title(), "not_captured": shot.problem, "found": shot.found()})).collect();
    let Some(name) = params["shot"].as_str() else {
        return Ok((json!({"task": id, "side": side.as_str(), "commit": kept.commit, "captures": listed}), None));
    };
    let ids = || kept.shots.iter().map(|shot| shot.id.as_str()).collect::<Vec<_>>().join(", ");
    let shot = kept.shots.iter().find(|shot| shot.id == name).ok_or_else(|| format!("no capture is named {name}; there are {}", ids()))?;
    if let Some(why) = &shot.problem {
        return Err(format!("{} was not captured: {why}", shot.title()));
    }
    let file = core::picture(&state, id, side, name).ok_or("its picture is gone")?;
    let png = std::fs::read(&file).map_err(|why| format!("its picture could not be read ({why})"))?;
    // A look counts for a reviewer of this work, at the commit it became.
    let look = Opened { task: id.to_owned(), shot: name.to_owned(), commit: kept.commit.clone() };
    let reviewer = all.iter().find(|t| side == Side::After && kept.commit.is_some() && t.worker_session.as_deref() == Some(session) && t.reads(id)).map(|t| t.id.clone());
    let noted = reviewer.is_some_and(|reviewer| {
        with_db(move |conn| {
            let Some(mut task) = crate::db::tasks::load(conn, &reviewer).ok().flatten() else { return false };
            if !task.opened.contains(&look) {
                task.opened.push(look);
                return save_task(conn, &task);
            }
            true
        })
        .unwrap_or(false)
    });
    let mut note = format!("{} ({}), {} at commit {}: {}.", shot.title(), shot.id, side.as_str(), kept.commit.as_deref().unwrap_or("unknown"), shot.url);
    let found = shot.found();
    if !found.is_empty() {
        note.push_str(&format!(" Measured: {found}."));
    }
    let facts = &shot.facts;
    if !core::facts_words(facts).is_empty() {
        note.push_str(&format!(" Where: {facts}"));
    }
    if kept.commit.is_none() {
        note.push_str(" It is of no one commit, so it settles no criterion: say that in not_checked.");
    } else if noted {
        note.push_str(&format!(" Baaz recorded that you opened it: name {name} in the evidence of a criterion it settles."));
    }
    let data = base64::engine::general_purpose::STANDARD.encode(png);
    Ok((json!({"image_base64": data, "path": file, "note": note}), noted.then(|| task.lead_session.clone())))
}

/// What a test serves: folders as if their project answered at [`seam::AT`],
/// and a page that answers every DevTools call a walk makes.
#[cfg(test)]
pub(crate) mod seam {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    pub(crate) const AT: &str = "http://localhost:4000";
    static SITES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    fn whole(folder: &Path) -> PathBuf {
        folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf())
    }

    /// Every folder at or under `root` answers.
    pub(crate) fn serve(root: &Path) {
        SITES.lock().unwrap().push(whole(root));
    }

    pub(super) fn on() -> bool {
        !SITES.lock().unwrap().is_empty()
    }

    pub(super) fn site(folder: &Path) -> Option<String> {
        SITES.lock().unwrap().iter().any(|root| whole(folder).starts_with(root)).then(|| AT.to_owned())
    }

    /// A page 14 px too wide, 8 × 8 in its picture.
    pub(super) fn page() -> aui_webview::FakeWebBackend {
        use base64::Engine as _;
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(8, 8, image::Rgb([9, 90, 200])).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
        let mut page = aui_webview::FakeWebBackend::new();
        for method in ["Page.enable", "Runtime.enable", "Network.enable", "Log.enable", "DOM.enable", "Accessibility.enable", "Emulation.setFocusEmulationEnabled", "Emulation.setDeviceMetricsOverride", "Network.setCacheDisabled", "Page.navigate"] {
            page.answer_call(method, "{}");
        }
        page.answer_call("Runtime.evaluate", &serde_json::json!({"result": {"value": {"url": AT, "overflow": {"by": 14}}}}).to_string());
        page.answer_call("Page.getLayoutMetrics", r#"{"cssContentSize": {"width": 390, "height": 500}}"#);
        page.answer_call("Page.captureScreenshot", &serde_json::json!({"data": data}).to_string());
        page
    }
}
