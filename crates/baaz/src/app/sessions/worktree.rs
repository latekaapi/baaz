//! A worktree per session: where a new session's worktree is
//! made, how its session is tied to the row, and how an unsent draft's
//! unused worktree goes. The git work is [`baaz_core::worktrees`], run off
//! the UI thread.
//!
//! Whether a new session gets one: [`OpenState::worktree_pick`] when
//! something asked (a draft moved into or out of a worktree), else the
//! project's own default ([`crate::projects::ProjectDefaults::worktree`]).
//! The session's folder (`workspace`) is the worktree; its project stays
//! the original one. The new-session row's "Own worktree" toggle and its
//! folder picker move an unsent draft through
//! [`Harness::move_draft_worktree`] and [`Harness::move_draft_to_project`].
//!
//! The lifecycle: archiving a worktree session preserves and
//! removes its worktree ([`Harness::archive_worktrees`]), unarchiving
//! brings it back ([`Harness::unarchive_with_worktrees`]), "Move back to the
//! project folder" hands its changes to the root ([`Harness::move_back_to_root`]),
//! and a session landing where another one is working is warned once
//! ([`Harness::warn_if_folder_busy`]). After each turn, at each reopen, and
//! when a send, a failed turn or a lost child finds it gone,
//! [`Harness::check_session_folder`] checks the session's folder. A worktree removed after landing
//! re-homes it to the project root, a folder gone holds its sends behind
//! Locate… ([`Harness::locate_session_folder`]).
//!
//! Part of [`Harness`]; see [`crate::app`] for what the entity owns.

use super::*;

use baaz_core::worktrees;

use crate::project_run::Declared;

use super::open::is_local_draft;

/// The environment a worktree's setup script inherits before its own
/// variables: Baaz's, with the login shell's `PATH` (a Dock launch's own
/// `PATH` finds no project tools).
fn setup_base_env() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let mut env: Vec<_> = std::env::vars_os().filter(|(key, _)| key != "PATH").collect();
    env.push(("PATH".into(), provider::env_path::login_path().to_owned()));
    env
}

/// [`Harness::worktree_move_refusal`]'s word for a draft whose lane has
/// not finished opening: not yet, rather than never.
const STILL_OPENING: &str = "the draft is still opening";

/// [`Harness::worktree_move_refusal`]'s word inside a capture, which never
/// makes a worktree in the person's repository.
const CAPTURE_NEVER: &str = "a capture never makes a worktree in the person's repository";

/// A session that runs in one of Baaz's worktrees
/// ([`Harness::worktree_members`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorktreeMember {
    /// Its provider's key (`codex`).
    pub(crate) provider: String,
    /// Its id.
    pub(crate) id: String,
    /// Its folder: the worktree.
    pub(crate) folder: String,
}

/// Where a new session runs ([`Harness::take_worktree_plan`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorktreePlan {
    /// The project root.
    Root,
    /// A new worktree of the project.
    New,
    /// This worktree, already made (a provider switch keeps the draft's).
    Reuse(String),
}

impl WorktreePlan {
    /// Whether the session runs in a worktree.
    pub(super) fn in_worktree(&self) -> bool {
        !matches!(self, Self::Root)
    }
}

impl Harness {
    /// Whether `folder` is one of Baaz's worktrees.
    pub(crate) fn in_worktree(folder: &str) -> bool {
        worktrees::is_worktree_folder(&crate::store::support_dir(), std::path::Path::new(folder))
    }

    /// Where the next new session in `project` runs, worktree-wise: the
    /// pick something made for it (taken), else — for a provider switch of
    /// a draft already in a worktree — that same worktree (the folder stays
    /// with the draft), else the project's default. A capture never makes
    /// one: the person's repository is off limits to it
    /// ([`crate::runtime::state_isolated`]).
    pub(super) fn take_worktree_plan(&mut self, project: Option<&str>, switch: Option<u64>, cx: &gpui::App) -> WorktreePlan {
        let pick = self.open_state.worktree_pick.take();
        if pick.is_none() && switch.is_some() {
            let replaced = self.open_state.replacing_id().and_then(|old| self.find_view(old, cx));
            if let Some(folder) = replaced.map(|view| view.read(cx).rt(cx).workspace_path().to_owned()) {
                if Self::in_worktree(&folder) {
                    return WorktreePlan::Reuse(folder);
                }
            }
        }
        let default = project
            .and_then(|id| self.session_list.read(cx).projects.find(id))
            .is_some_and(|project| project.defaults.worktree);
        if !pick.unwrap_or(default) {
            return WorktreePlan::Root;
        }
        if crate::runtime::state_isolated() {
            crate::baaz_log!("worktree: a capture makes none; the session opens in the project root");
            return WorktreePlan::Root;
        }
        WorktreePlan::New
    }

    /// Make a worktree of `root` off the UI thread, then open the new
    /// session's lane in it (`open_new_on_provider`, as any new session).
    /// Verbs wait meanwhile and a second `new` is refused (a switch holds
    /// them already; a plain new marks itself with [`OpenState::begin_open`]).
    /// A worktree that lands after the person moved on is removed unused.
    /// When git refuses, a plain new session opens in the project root and
    /// a toast says why; a draft being moved stays where it was.
    pub(super) fn open_in_new_worktree(
        &mut self,
        wanted: ProviderId,
        project: Option<String>,
        root: String,
        switch: Option<u64>,
        agent: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let epoch = switch.is_none().then(|| self.open_state.begin_open());
        let state_dir = crate::store::support_dir();
        let prefix = crate::layout::Layout::get(cx).worktree_branch_prefix();
        let (work_root, work_project) = (root.clone(), project.clone());
        let work = move || {
            let made = worktrees::create_from(&worktrees::CreateSpec {
                state_dir: &state_dir,
                project_root: std::path::Path::new(&work_root),
                project_id: work_project.as_deref(),
                branch_prefix: &prefix,
                name: None, base: None,
            });
            // The session's own copy-on-write clone
            // of the main folder's installed dependencies, as a task
            // worktree gets (5.11), so its tests and dev server run there
            // without an install. Never build output.
            let lent = match &made {
                Ok((worktree, _)) => worktrees::lend_dependencies(std::path::Path::new(&work_root), &worktree.path),
                Err(_) => worktrees::Lent::default(),
            };
            (made, lent)
        };
        self.wire_call_in(cx, work, move |this, (made, lent), window, cx| {
            let current = match (switch, epoch) {
                (Some(switch), _) => this.open_state.replaces_under(switch),
                (None, Some(epoch)) => this.open_state.is_current_open(epoch),
                (None, None) => false,
            };
            match made {
                Ok((worktree, _)) if !current => {
                    crate::baaz_log!("worktree: the new session moved on before {} was made", worktree.path.display());
                    Self::discard_worktree_in_background(worktree, cx);
                }
                Ok((worktree, base)) => {
                    let folder = worktree.path.to_string_lossy().into_owned();
                    // Say which commit it starts from.
                    this.overlays.update(cx, |overlays, cx| overlays.toast("New worktree", worktrees::base_line(&base), cx));
                    if let Some(body) = left_out_line(&lent) {
                        this.overlays.update(cx, |overlays, cx| overlays.warn_toast("Packages not copied", body, cx));
                    }
                    this.run_worktree_setup(worktree, cx);
                    this.open_new_with_agent(wanted, project, folder, switch, agent, window, cx);
                }
                Err(error) => {
                    crate::baaz_log!("worktree: not made ({error})");
                    this.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't make a worktree", error, cx));
                    if !current {
                        return;
                    }
                    if switch.is_some() {
                        this.abandon_switch(cx);
                    } else {
                        this.open_new_with_agent(wanted, project, root, None, agent, window, cx);
                    }
                }
            }
        });
    }

    /// [`Self::run_worktree_setup`] for a worktree made outside a new
    /// session (a branch's). A worker's waits for its setup instead
    /// ([`Self::setup_before_worker`]).
    pub(crate) fn run_worktree_setup_for(&mut self, worktree: worktrees::Worktree, cx: &mut Context<Self>) {
        self.run_worktree_setup(worktree, cx);
    }

    /// The project's `setup` script, once, in the background: the lane is
    /// not held for it. One the person has not agreed to in this project is
    /// shown first. A failure keeps the worktree and says so.
    fn run_worktree_setup(&mut self, worktree: worktrees::Worktree, cx: &mut Context<Self>) {
        let state_dir = crate::store::support_dir();
        let work = move || {
            let agreed = Declared::Setup.agreed(&worktree.project_root);
            let outcome = worktrees::run_setup_once(&state_dir, &worktree, agreed.as_deref(), &setup_base_env(), worktrees::SETUP_TIMEOUT);
            let log = worktree.setup_log();
            let line = matches!(outcome, worktrees::SetupOutcome::Failed(_)).then(|| worktrees::setup_error_line(&log)).flatten();
            (worktree.path, log, line, outcome)
        };
        self.wire_call_in(cx, work, |this, (folder, log, line, outcome), _, cx| match outcome {
            worktrees::SetupOutcome::Failed(why) => {
                this.say_setup_failed(&log, line, &why, cx);
            }
            worktrees::SetupOutcome::NotAgreed(command) => this.ask_worktree_setup(&folder, &command, cx),
            _ => {}
        });
    }

    /// Teardowns that did not run cleanly since the last look, said in a
    /// toast each (plan 100 §5.3). Removals run off the UI thread, by many
    /// paths, so they leave notes ([`worktrees::take_teardown_notes`]).
    pub(crate) fn say_teardown_notes(&mut self, cx: &mut Context<Self>) {
        for note in worktrees::take_teardown_notes() {
            self.overlays.update(cx, |overlays, cx| overlays.warn_toast("Teardown", note, cx));
        }
    }

    /// A worktree's setup failed: the line that says what went wrong leads
    /// (the toast shows one line); the whole output is a press away. The
    /// worktree is kept.
    fn say_setup_failed(&mut self, log: &std::path::Path, line: Option<String>, why: &str, cx: &mut Context<Self>) -> String {
        let body = line.unwrap_or_else(|| format!("The project's setup script failed ({why})."));
        if log.is_file() {
            self.overlays.update(cx, |overlays, cx| overlays.warn_toast_with_file("Setup failed", body.clone(), "Show log", log, cx));
        } else {
            self.overlays.update(cx, |overlays, cx| overlays.warn_toast("Setup failed", body.clone(), cx));
        }
        body
    }

    /// A writer's worktree's setup, run to its end before the worker opens
    /// (Plan 100 §8): a worker that starts on a half-set-up folder, or one
    /// whose setup never ran, fails its check for reasons that are not its
    /// own. A setup the person has not agreed to is asked on the lead's
    /// card (`lead`), which waits for them, never in a dialog that another
    /// dialog can skip. Resolves to why setup did not run (failed, or not
    /// agreed to), `None` when it ran, ran before, or the project declares
    /// none.
    pub(crate) fn setup_before_worker(&mut self, lead: String, worktree: worktrees::Worktree, cx: &mut Context<Self>) -> gpui::Task<Option<String>> {
        let state_dir = crate::store::support_dir();
        let run = move |worktree: worktrees::Worktree| {
            let agreed = Declared::Setup.agreed(&worktree.project_root);
            let outcome = worktrees::run_setup_once(&state_dir, &worktree, agreed.as_deref(), &setup_base_env(), worktrees::SETUP_TIMEOUT);
            let log = worktree.setup_log();
            let line = matches!(outcome, worktrees::SetupOutcome::Failed(_)).then(|| worktrees::setup_error_line(&log)).flatten();
            (outcome, log, line)
        };
        cx.spawn(async move |this, cx| {
            let first = worktree.clone();
            let run_bg = run.clone();
            let (mut outcome, mut log, mut line) = cx.background_spawn(async move { run_bg(first) }).await;
            if let worktrees::SetupOutcome::NotAgreed(command) = &outcome {
                // Shown to the person as it is, like the setup dialog: the
                // refusal list is for what an agent types (docs/90 4.10).
                let command = command.clone();
                let (tx, rx) = futures::channel::oneshot::channel::<Result<(), String>>();
                let line_shown = command.clone();
                let _ = this.update(cx, |this, cx| {
                    if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &lead, cx) {
                        runtime.update(cx, |rt, cx| rt.ask_declared_setup(&line_shown, Box::new(move |answer| drop(tx.send(answer))), cx));
                    }
                });
                if !matches!(rx.await, Ok(Ok(()))) {
                    return Some(format!("the person did not agree to `{}` from {}", command.trim(), worktrees::PROJECT_FILE));
                }
                let (project, agreed) = (worktree.project_root.clone(), command.clone());
                if let Err(why) = cx.background_spawn(async move { Declared::Setup.agree(&project, &agreed) }).await {
                    return Some(format!("Baaz could not record the yes to the project's setup ({why})"));
                }
                (outcome, log, line) = cx.background_spawn(async move { run(worktree) }).await;
            }
            match outcome {
                worktrees::SetupOutcome::Failed(why) => this.update(cx, |this, cx| this.say_setup_failed(&log, line, &why, cx)).ok().or(Some(why)),
                worktrees::SetupOutcome::NotAgreed(command) => Some(format!("`{}` in {} changed while the person was asked", command.trim(), worktrees::PROJECT_FILE)),
                worktrees::SetupOutcome::Ran | worktrees::SetupOutcome::AlreadyRan | worktrees::SetupOutcome::NotDeclared => None,
            }
        })
    }

    /// Show the `setup` a new worktree would run. A dialog already up is
    /// never replaced: the setup is skipped, and a toast says so.
    fn ask_worktree_setup(&mut self, folder: &std::path::Path, command: &str, cx: &mut Context<Self>) {
        if self.overlays.read(cx).dialog().is_some() {
            let body = format!("{} has a setup command you have not agreed to yet. It was not run in the new worktree.", worktrees::PROJECT_FILE);
            self.overlays.update(cx, |overlays, cx| overlays.toast("Setup skipped", body, cx));
            return;
        }
        self.set_dialog(cx, crate::overlays::Dialog {
            title: "Run this project's setup?".into(),
            detail: format!(
                "{} asks for this in every new worktree:\n\n{}\n\nBaaz asks once, and again if the command changes.",
                worktrees::PROJECT_FILE,
                command.trim()
            ),
            kind: aui::overlay::DialogKind::Warning,
            primary: "Run setup",
            action: crate::overlays::DialogAction::SetupWorktree,
            archive_target: Some(format!("{}\n{command}", folder.display())),
        });
    }

    /// The confirm's Run setup, for the folder and command it showed. One
    /// that changed since is shown again rather than run.
    pub(crate) fn confirm_worktree_setup(&mut self, target: Option<&str>, cx: &mut Context<Self>) {
        let Some((folder, command)) = target.and_then(|target| target.split_once('\n')) else { return };
        let Some(worktree) = worktrees::by_path(&crate::store::support_dir(), std::path::Path::new(folder)) else {
            self.overlays.update(cx, |overlays, cx| overlays.toast("Setup not run", "Its worktree is gone.", cx));
            return;
        };
        match Declared::Setup.agree(&worktree.project_root, command) {
            Ok(()) => self.run_worktree_setup(worktree, cx),
            Err(why) => {
                self.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't run setup", why, cx));
            }
        }
    }

    /// A session landed in `workspace`: when that is one of Baaz's
    /// worktrees, tie its row to the session (and relock it in the
    /// session's name). Queued behind the session's record.
    pub(super) fn link_worktree_session(&mut self, provider_id: ProviderId, session_id: &str, workspace: &str, cx: &mut Context<Self>) {
        if !Self::in_worktree(workspace) {
            return;
        }
        let state_dir = crate::store::support_dir();
        let (provider_key, id, folder) = (provider_id.as_str().to_owned(), session_id.to_owned(), std::path::PathBuf::from(workspace));
        cx.background_spawn(async move {
            if !worktrees::link_session(&state_dir, &provider_key, &id, &folder) {
                crate::baaz_log!("worktree: {} has no row to tie session {id} to", folder.display());
            }
        })
        .detach();
    }

    /// An unsent draft in `workspace` is going for good: when that is one of
    /// Baaz's worktrees, remove it — unless it has changes, when it stays
    /// (archiving its session is what preserves and removes such a one).
    pub(super) fn release_unused_worktree(&mut self, workspace: &str, cx: &mut Context<Self>) {
        if !Self::in_worktree(workspace) {
            return;
        }
        let state_dir = crate::store::support_dir();
        let folder = std::path::PathBuf::from(workspace);
        cx.background_spawn(async move {
            if let Some(worktree) = worktrees::by_path(&state_dir, &folder) {
                if let Err(error) = worktrees::discard_unused(&state_dir, &worktree) {
                    crate::baaz_log!("worktree: {} not removed ({error})", folder.display());
                }
            }
        })
        .detach();
    }

    fn discard_worktree_in_background(worktree: worktrees::Worktree, cx: &mut Context<Self>) {
        let state_dir = crate::store::support_dir();
        cx.background_spawn(async move {
            if let Err(error) = worktrees::discard_unused(&state_dir, &worktree) {
                crate::baaz_log!("worktree: {} not removed ({error})", worktree.path.display());
            }
        })
        .detach();
    }

    /// Each of `ids` that runs in one of Baaz's worktrees, with its
    /// provider's key and its folder: read from its provider record, else its
    /// open view, else its sidebar row.
    pub(crate) fn worktree_members(&self, ids: &[String], cx: &gpui::App) -> Vec<WorktreeMember> {
        let list = self.session_list.read(cx);
        ids.iter()
            .filter_map(|id| {
                let entry = list.sessions.iter().find(|entry| &entry.id == id);
                let record = list.provider_sessions.get(id);
                let view = self.find_view(id, cx);
                // The folder as the session opened it first: a row's is
                // canonical, which may spell the state dir differently.
                let folder = record
                    .and_then(|record| record.workspace.clone())
                    .or_else(|| view.as_ref().map(|view| view.read(cx).rt(cx).workspace_path().to_owned()))
                    .or_else(|| entry.and_then(|entry| entry.workspace.clone()))?;
                if !Self::in_worktree(&folder) {
                    return None;
                }
                let provider = record
                    .map(|record| record.provider.clone())
                    .or_else(|| entry.map(|entry| entry.provider.as_str().to_owned()))
                    .or_else(|| view.as_ref().map(|view| view.read(cx).rt(cx).provider_kind().as_str().to_owned()))?;
                Some(WorktreeMember { provider, id: id.clone(), folder })
            })
            .collect()
    }

    /// Whether a worker one of `leads` started is at work: what it brings
    /// back would reach nobody once its lead is put away. Says so,
    /// with what the person was doing (`then`), when one is.
    pub(crate) fn held_by_worker(&self, leads: &[String], then: &str, cx: &mut Context<Self>) -> bool {
        let at_work = {
            let list = self.session_list.read(cx);
            let workers = self.registry.orchestra.workers.keys().filter(|worker| list.worker_leads.get(*worker).is_some_and(|lead| leads.contains(lead)));
            workers.filter(|worker| self.registry.find_runtime(self.active.as_ref(), worker, cx).is_some_and(|runtime| runtime.read(cx).turn.busy())).count()
        };
        if at_work > 0 {
            let (title, them) = if at_work == 1 { ("Its worker is still working".to_owned(), "it") } else { (format!("{at_work} of its workers are still working"), "them") };
            let detail = format!("Stop {them}, or let {them} finish, then {then}.");
            self.overlays.update(cx, |overlays, cx| overlays.toast(title, detail, cx));
        }
        at_work > 0
    }

    /// The first of `members` with a turn running: a worktree is never
    /// removed from under its agent.
    pub(crate) fn busy_worktree_member<'a>(&self, members: &'a [WorktreeMember], cx: &gpui::App) -> Option<&'a WorktreeMember> {
        members.iter().find(|member| {
            self.registry.find_runtime(self.active.as_ref(), &member.id, cx).is_some_and(|runtime| runtime.read(cx).turn.busy())
        })
    }

    /// Archive each member's worktree off the UI thread: its
    /// work preserved to a hidden ref named by the session's uuid, the
    /// snapshot on its row, the folder removed, the branch kept. A failure
    /// keeps the worktree and says why.
    pub(crate) fn archive_worktrees(&mut self, members: Vec<WorktreeMember>, cx: &mut Context<Self>) {
        if members.is_empty() {
            return;
        }
        let state_dir = crate::store::support_dir();
        let work = move || {
            worktrees::one_at_a_time(|| members
                .into_iter()
                .filter_map(|member| {
                    let folder = std::path::PathBuf::from(&member.folder);
                    let (worktree, key) = worktrees::for_session(&state_dir, &member.provider, &member.id, Some(&folder))?;
                    worktrees::archive(&state_dir, &worktree, &key).err()
                })
                .collect::<Vec<String>>())
        };
        self.wire_call_in(cx, work, |this, failures, _, cx| {
            if let Some(error) = failures.into_iter().next() {
                crate::baaz_log!("worktree: archive left it in place ({error})");
                let body = format!("Its worktree is kept as it was ({error}).");
                this.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't archive the worktree", body, cx));
            }
            this.say_teardown_notes(cx);
            this.invalidate_list(cx);
        });
    }

    /// Unarchive `ids` (a chain, as one): a member whose worktree was
    /// archived gets it back first, off the UI thread (folder added on its
    /// branch, its work put back unstaged, re-locked), and the rows return
    /// once that is done, so no session opens onto a missing folder. With
    /// no worktree among them the rows return at once.
    pub(crate) fn unarchive_with_worktrees(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        fn unarchive(meta: &mut SessionMeta) {
            meta.archived = false;
        }
        let members = self.worktree_members(&ids, cx);
        if members.is_empty() {
            self.set_overrides(&ids, unarchive, cx);
            return;
        }
        let state_dir = crate::store::support_dir();
        let work = move || worktrees::one_at_a_time(|| {
            let mut notes = Vec::new();
            let mut moved = Vec::new();
            let mut back = Vec::new();
            for member in members {
                let folder = std::path::PathBuf::from(&member.folder);
                let Some((worktree, _)) = worktrees::for_session(&state_dir, &member.provider, &member.id, Some(&folder)) else {
                    continue;
                };
                if worktree.snapshot.is_none() {
                    continue;
                }
                match worktrees::restore(&state_dir, &worktree) {
                    Ok(restored) => {
                        back.push(restored.worktree.clone());
                        if restored.worktree.path != folder {
                            notes.push(format!("Its old folder was taken; it is back at {}.", restored.worktree.path.display()));
                            moved.push((member.id.clone(), restored.worktree.path.to_string_lossy().into_owned()));
                        }
                        notes.extend(restored.note);
                    }
                    Err(error) => notes.push(format!("Its worktree did not come back ({error}).")),
                }
            }
            (notes, moved, back)
        });
        self.wire_call_in(cx, work, move |this, (notes, moved, back), _, cx| {
            // A teardown that ran when it was archived undid its setup
            // (plan 100 §5.3): set up again. One whose setup still stands
            // is not run twice (`run_setup_once`).
            for worktree in back {
                this.run_worktree_setup(worktree, cx);
            }
            // A worktree back at a fresh folder: the session's record names
            // it, so its next reopen (and its terminal) starts there.
            if !moved.is_empty() {
                this.session_list.update(cx, |list, _| {
                    for (id, folder) in &moved {
                        if let Some(record) = list.provider_sessions.get_mut(id) {
                            record.workspace = Some(folder.clone());
                        }
                    }
                });
                this.persist_provider_sessions(cx);
                this.merge_provider_rows(cx);
            }
            this.set_overrides(&ids, unarchive, cx);
            if let Some(note) = notes.into_iter().next() {
                crate::baaz_log!("worktree: unarchive: {note}");
                this.overlays.update(cx, |overlays, cx| overlays.toast("Worktree restored with a note", note, cx));
            }
        });
    }

    /// Whether "Move back to the project folder" is offered on the open
    /// session: it runs in one of Baaz's worktrees, has no turn
    /// running, and its provider resumes a session in a folder the app
    /// names ([`provider::ProviderTrait::ResumesInNamedFolder`]). Claude
    /// Code and Codex follow a landed session to the project folder too
    /// , but landing is their way back: it is not offered.
    pub(crate) fn move_back_offered(&self, cx: &gpui::App) -> bool {
        self.active.as_ref().is_some_and(|view| {
            let rt = view.read(cx).rt(cx);
            Self::in_worktree(rt.workspace_path())
                && rt.provider_kind().has(provider::ProviderTrait::ResumesInNamedFolder)
                && !rt.turn.busy()
                && !is_local_draft(&rt.session_id)
        })
    }

    /// "Move back to the project folder" on the open
    /// session: its worktree's changes (branch commits and uncommitted
    /// work) land in the project root as uncommitted changes, the worktree
    /// is preserved and removed (branch kept), and the session reopens in
    /// the root. Refused, with nothing changed, when the changes would not
    /// apply cleanly there, or when [`Self::move_back_offered`] says no.
    pub(crate) fn move_back_to_root(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if !self.move_back_offered(cx) {
            return Err("the open session cannot move back to its project folder".into());
        }
        let session_id = self.active_id(cx).ok_or("no open session")?;
        let member = self.worktree_members(std::slice::from_ref(&session_id), cx).into_iter().next().ok_or("the session runs in no worktree")?;
        let state_dir = crate::store::support_dir();
        let work = move || {
            worktrees::one_at_a_time(|| {
                let folder = std::path::PathBuf::from(&member.folder);
                let (worktree, key) = worktrees::for_session(&state_dir, &member.provider, &member.id, Some(&folder))
                    .ok_or_else(|| "Baaz has no record of this worktree.".to_owned())?;
                worktrees::move_back(&state_dir, &worktree, &key)?;
                Ok::<String, String>(worktree.project_root.to_string_lossy().into_owned())
            })
        };
        self.wire_call_in(cx, work, move |this, moved, window, cx| match moved {
            Ok(root) => {
                this.say_teardown_notes(cx);
                this.reopen_in_folder(&session_id, root, window, cx);
                this.overlays.update(cx, |overlays, cx| {
                    overlays.toast("Moved to the project folder", "The worktree's changes are in the project folder, uncommitted.", cx)
                });
            }
            Err(error) => {
                crate::baaz_log!("worktree: move back refused ({error})");
                this.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't move back", error, cx));
            }
        });
        Ok(())
    }

    /// The session now runs in `folder`: its record says so, its lane
    /// closes, and — when it is the open one — it reopens there (the
    /// provider resumes it in the folder its `ResumeSession` names); a
    /// parked one reopens there when next opened. The caller says why.
    fn reopen_in_folder(&mut self, session_id: &str, folder: String, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.registry.find_runtime(self.active.as_ref(), session_id, cx).map(|runtime| runtime.read(cx).workspace_path().to_owned());
        if let Some(from) = from.filter(|from| !from.is_empty() && *from != folder) {
            crate::download_notes::push(session_id, crate::branches::moved_folder_note(&from, &folder));
        }
        self.session_list.update(cx, |list, _| {
            if let Some(record) = list.provider_sessions.get_mut(session_id) {
                record.workspace = Some(folder.clone());
            }
        });
        self.persist_provider_sessions(cx);
        self.merge_provider_rows(cx);
        self.registry.forget_where(|id| id == session_id);
        let was_active = self.active.as_ref().is_some_and(|view| view.read(cx).rt(cx).session_id == session_id);
        if was_active {
            // Words in the composer wait there again after the reopen: the
            // new view takes back what is kept for the session.
            self.keep_drafts_now(cx);
            self.active = None;
            self.resume(session_id.to_owned(), window, cx);
        }
    }

    /// Look at `session_id`'s folder off the UI
    /// thread ([`worktrees::folder_state`]) and say what was found
    /// ([`Self::apply_folder_state`]). Run after each turn settles, at
    /// each reopen, after a failed turn, and when the session itself found
    /// its folder gone at a send or reported `SessionEvent::FolderGone`.
    pub(crate) fn check_session_folder(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if is_local_draft(session_id) {
            return;
        }
        let folder = self
            .session_list
            .read(cx)
            .provider_sessions
            .get(session_id)
            .and_then(|record| record.workspace.clone())
            .or_else(|| self.find_view(session_id, cx).map(|view| view.read(cx).rt(cx).workspace_path().to_owned()))
            .unwrap_or_default();
        if folder.is_empty() {
            return;
        }
        let state_dir = crate::store::support_dir();
        let id = session_id.to_owned();
        let work = move || worktrees::folder_state(&state_dir, std::path::Path::new(&folder));
        self.wire_call_in(cx, work, move |this, state, window, cx| {
            this.apply_folder_state(&id, state, cx);
            this.follow_landed_folder(&id, window, cx);
        });
    }

    ///  a session whose worktree landed and went reopens in
    /// the project folder its record now names. Its open lane still stood in
    /// the removed one: an agent's next command had no folder to run in, and
    /// a branch of the session was made there ("This session's folder was
    /// moved or deleted"). Waits for a turn still running; the look after
    /// that turn does it.
    fn follow_landed_folder(&mut self, session_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let landed = self.session_list.read(cx).folder_marks.get(session_id) == Some(&crate::session_list::FolderMark::Landed);
        let record = self.session_list.read(cx).provider_sessions.get(session_id).and_then(|record| record.workspace.clone());
        let Some(folder) = record.filter(|folder| landed && std::path::Path::new(folder).is_dir()) else { return };
        let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), session_id, cx) else { return };
        let (gone, busy) = {
            let rt = runtime.read(cx);
            (!std::path::Path::new(rt.workspace_path()).is_dir(), rt.working() || rt.is_opening_lane())
        };
        if gone && !busy {
            crate::baaz_log!("worktree: session {session_id} reopens in {folder}");
            self.reopen_in_folder(session_id, folder, window, cx);
        }
    }

    /// What [`Self::check_session_folder`] found, said on the session:
    /// - **there**: a missing mark goes, with its banner;
    /// - **landed** (its worktree removed after its branch landed; the row
    ///   is already forgotten): marked landed, its record re-homed to the
    ///   project root, and its banner says so once;
    /// - **missing**: marked, and the quiet banner with Locate… holds its
    ///   sends.
    ///
    /// The marks live in the session list.
    pub(crate) fn apply_folder_state(&mut self, session_id: &str, state: worktrees::FolderState, cx: &mut Context<Self>) {
        let runtime = self.registry.find_runtime(self.active.as_ref(), session_id, cx);
        let before = self.session_list.read(cx).folder_marks.get(session_id).copied();
        match state {
            worktrees::FolderState::Present => {
                if before == Some(crate::session_list::FolderMark::Missing) {
                    self.session_list.update(cx, |list, _| list.folder_marks.remove(session_id));
                }
                if let Some(runtime) = runtime {
                    runtime.update(cx, |rt, cx| {
                        rt.folder.note_folder_present();
                        rt.clear_folder_missing(cx);
                    });
                    // Reopened where it landed: said here, once.
                    let there = std::path::Path::new(runtime.read(cx).workspace_path()).is_dir();
                    if there && before == Some(crate::session_list::FolderMark::Landed) {
                        self.session_list.update(cx, |list, _| list.folder_marks.remove(session_id));
                        runtime.update(cx, |rt, cx| rt.show_landed(cx));
                    }
                }
            }
            worktrees::FolderState::Landed { root } => {
                let root = root.to_string_lossy().into_owned();
                self.session_list.update(cx, |list, _| {
                    list.folder_marks.insert(session_id.to_owned(), crate::session_list::FolderMark::Landed);
                    if let Some(record) = list.provider_sessions.get_mut(session_id) {
                        record.workspace = Some(root.clone());
                    }
                });
                self.persist_provider_sessions(cx);
                self.merge_provider_rows(cx);
                crate::baaz_log!("worktree: session {session_id}'s worktree was removed after landing; re-homed to {root}");
                // What its agent left running there
                // (a dev server) goes with the worktree.
                self.stop_agent_jobs(&[session_id.to_owned()], "its worktree was removed", cx);
                if let Some(runtime) = runtime {
                    runtime.update(cx, |rt, cx| {
                        rt.clear_folder_missing(cx);
                        rt.show_landed(cx);
                    });
                }
                self.invalidate_list(cx);
            }
            worktrees::FolderState::Missing => {
                if before != Some(crate::session_list::FolderMark::Missing) {
                    crate::baaz_log!("session {session_id}: its folder is gone; sends held");
                    // A worktree removed without landing (the
                    // agent's own `git worktree remove`) takes its agent's
                    // jobs with it too. A plain folder that went is left: it
                    // may come back (Locate…).
                    let in_worktree = self
                        .session_list
                        .read(cx)
                        .provider_sessions
                        .get(session_id)
                        .and_then(|record| record.workspace.clone())
                        .is_some_and(|folder| Self::in_worktree(&folder));
                    if in_worktree {
                        self.stop_agent_jobs(&[session_id.to_owned()], "its worktree was removed", cx);
                    }
                    self.session_list.update(cx, |list, _| {
                        list.folder_marks.insert(session_id.to_owned(), crate::session_list::FolderMark::Missing);
                    });
                }
                if let Some(runtime) = runtime {
                    runtime.update(cx, |rt, cx| rt.show_folder_missing(cx));
                }
            }
        }
    }

    /// "Locate…" on the missing-folder banner: the folder
    /// panel Add project uses; the chosen folder re-homes the session
    /// ([`Self::relocate_session`]). Cancel leaves the banner up.
    pub(crate) fn locate_session_folder(&mut self, runtime: Entity<SessionRuntime>, cx: &mut Context<Self>) {
        let session_id = runtime.read(cx).session_id.clone();
        let paths = crate::file_panel::pick_paths(false, true, false, Some("Locate"), cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            if let Some(paths) = paths.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(folder) = paths.first() {
                        if let Err(why) = this.relocate_session(&session_id, folder, Some(window), cx) {
                            this.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't use that folder", why, cx));
                        }
                    }
                });
            }
        }));
    }

    /// The session `session_id` now lives in `folder` (Locate…): its record
    /// says so, its missing mark and banner go, and — open, idle — it
    /// reopens there. `Err` when `folder` is no folder.
    pub(crate) fn relocate_session(&mut self, session_id: &str, folder: &std::path::Path, window: Option<&mut Window>, cx: &mut Context<Self>) -> Result<(), String> {
        if !folder.is_dir() {
            return Err(format!("{} is not a folder", folder.display()));
        }
        let folder = folder.to_string_lossy().into_owned();
        self.session_list.update(cx, |list, _| {
            list.folder_marks.remove(session_id);
        });
        if let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), session_id, cx) {
            runtime.update(cx, |rt, cx| rt.clear_folder_missing(cx));
        }
        crate::baaz_log!("session {session_id}: located at {folder}");
        self.move_project_with(session_id, &folder, cx);
        match window {
            Some(window) => self.reopen_in_folder(session_id, folder, window, cx),
            None => {
                self.session_list.update(cx, |list, _| {
                    if let Some(record) = list.provider_sessions.get_mut(session_id) {
                        record.workspace = Some(folder.clone());
                    }
                });
                self.persist_provider_sessions(cx);
                self.merge_provider_rows(cx);
            }
        }
        Ok(())
    }

    ///  the located session's folder was its project's own, so
    /// the project moved: the project's record, and every other session that
    /// ran there (a kept view of one goes, its agent stands in the old
    /// folder). the records, the marks and the parked views.
    fn move_project_with(&mut self, session_id: &str, to: &str, cx: &mut Context<Self>) {
        let from = self.registry.find_runtime(self.active.as_ref(), session_id, cx).map(|runtime| runtime.read(cx).workspace_path().to_owned());
        let from = from.filter(|from| !from.is_empty()).or_else(|| {
            self.session_list.read(cx).provider_sessions.get(session_id).and_then(|record| record.workspace.clone())
        });
        let Some(from) = from else { return };
        let moved = self.session_list.update(cx, |list, _| list.projects.move_root(std::path::Path::new(&from), std::path::Path::new(to)));
        let Some(project) = moved else { return };
        crate::baaz_log!("project {project}: its folder is {to} now");
        crate::projects::write(&self.session_list.read(cx).projects);
        let others = self.session_list.update(cx, |list, _| {
            let mut others = std::collections::HashSet::new();
            for (id, record) in list.provider_sessions.iter_mut() {
                if id != session_id && record.workspace.as_deref() == Some(from.as_str()) {
                    record.workspace = Some(to.to_owned());
                    others.insert(id.clone());
                }
            }
            list.folder_marks.retain(|id, _| !others.contains(id));
            others
        });
        self.registry.forget_where(|id| others.contains(id));
        self.note_project_changed(cx);
    }

    #[cfg(feature = "probe")]
    /// `folder-gone:<landed|missing>`: [`Self::apply_folder_state`] on the
    /// open session as if its folder had been found landed (re-homed to the
    /// current project's root) or missing — no folder is touched. Fails with
    /// no open session, or nothing to re-home to.
    pub(crate) fn step_folder_gone(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let id = self.active.as_ref().map(|view| view.read(cx).rt(cx).session_id.clone()).ok_or("no open session")?;
        let state = match rest.trim() {
            "landed" => {
                let root = self.current_project(cx).map(|project| project.root.clone()).ok_or("no current project to re-home to")?;
                worktrees::FolderState::Landed { root }
            }
            "missing" => worktrees::FolderState::Missing,
            other => return Err(format!("folder-gone wants landed or missing, not {other:?}")),
        };
        self.apply_folder_state(&id, state, cx);
        Ok(())
    }

    /// Why the open session `runtime` cannot move now, or `Ok`: only the
    /// open unsent draft, and not while it is already moving
    /// ([`SessionRuntime::is_moving`]). `Ok(true)` when its lane is still
    /// opening — the callers say "not yet" for that ([`STILL_OPENING`]),
    /// after their own refusals. What the worktree toggle and the folder
    /// picker share.
    pub(super) fn draft_move_refusal(&self, runtime: &Entity<SessionRuntime>, cx: &gpui::App) -> Result<bool, String> {
        let (id, opening, moving) = {
            let rt = runtime.read(cx);
            (rt.session_id.clone(), rt.is_opening_lane(), rt.is_moving())
        };
        if self.active.as_ref().is_none_or(|view| view.read(cx).runtime() != runtime) {
            return Err("only the open session moves".into());
        }
        // A lane still opening is a new draft only when nothing stored
        // names it (a reopen of a session with turns opens too).
        let unsent = if is_local_draft(&id) {
            self.is_live_draft(&id, cx)
        } else if opening {
            let list = self.session_list.read(cx);
            !list.provider_sessions.contains_key(&id) && !list.sessions.iter().any(|entry| entry.id == id)
        } else {
            self.open_state.is_unsent(&id) && self.is_live_draft(&id, cx)
        };
        if !unsent {
            return Err("only an unsent draft moves".into());
        }
        if moving {
            return Err("the draft is already moving".into());
        }
        Ok(opening && !is_local_draft(&id))
    }

    /// Why the session `runtime` cannot move into (`on`) or out of a
    /// worktree now, or `Ok`: [`Self::draft_move_refusal`], and a draft
    /// with a lane, not already there, and — into one — with a project,
    /// outside a capture.
    pub(crate) fn worktree_move_refusal(&self, runtime: &Entity<SessionRuntime>, on: bool, cx: &gpui::App) -> Result<(), String> {
        if is_local_draft(&runtime.read(cx).session_id) && self.active.as_ref().is_some_and(|view| view.read(cx).runtime() == runtime) {
            return Err("a local draft has no lane to move".into());
        }
        let opening = self.draft_move_refusal(runtime, cx).map_err(|why| {
            if why == "only an unsent draft moves" { "only an unsent draft moves into or out of a worktree".to_owned() } else { why }
        })?;
        let folder = runtime.read(cx).workspace_path().to_owned();
        if Self::in_worktree(&folder) == on {
            return Err(format!("the draft already runs {}", if on { "in a worktree" } else { "in the project root" }));
        }
        if on && crate::runtime::state_isolated() {
            return Err(CAPTURE_NEVER.into());
        }
        if on && self.current_project(cx).is_none() {
            return Err("no project to make a worktree of".into());
        }
        // Last, so an offer can tell "not yet" from "never"
        // ([`Self::warn_if_folder_busy`]).
        if opening {
            return Err(STILL_OPENING.into());
        }
        Ok(())
    }

    /// Move the open unsent draft `runtime` into a new worktree of its
    /// project (`on`), or back to the project root, through the replace a
    /// provider switch uses (same provider). `Err` when
    /// [`Self::worktree_move_refusal`] says it cannot.
    pub(crate) fn move_draft_worktree(&mut self, runtime: Entity<SessionRuntime>, on: bool, cx: &mut Context<Self>) -> Result<(), String> {
        self.worktree_move_refusal(&runtime, on, cx)?;
        let provider = runtime.read(cx).provider_kind();
        self.open_state.worktree_pick = Some(on);
        self.on_switch_provider(runtime, &provider, cx);
        Ok(())
    }

    /// [`Self::move_draft_worktree`], except that a draft whose lane is
    /// still opening is not refused: the move is
    /// queued on the open ([`OpenState::worktree_after_open`]) and made
    /// when the draft lands ([`Self::move_queued_worktree`]). Any other
    /// refusal is returned as it is.
    pub(crate) fn move_draft_worktree_when_open(&mut self, runtime: Entity<SessionRuntime>, on: bool, cx: &mut Context<Self>) -> Result<(), String> {
        match self.worktree_move_refusal(&runtime, on, cx) {
            Err(why) if why == STILL_OPENING => {
                let id = runtime.read(cx).session_id.clone();
                crate::baaz_log!("worktree: {id} is still opening; it moves {} once it lands", if on { "into a worktree" } else { "to the project root" });
                self.open_state.worktree_after_open = Some((id, on));
                Ok(())
            }
            _ => self.move_draft_worktree(runtime, on, cx),
        }
    }

    /// The draft `provisional` landed: when a worktree move was queued on
    /// it while it opened ([`Self::move_draft_worktree_when_open`]), make
    /// it now on `runtime` (the landed draft). A move that can no longer be
    /// made (the person sent meanwhile, or moved on) says why in a toast.
    pub(super) fn move_queued_worktree(&mut self, provisional: &str, runtime: Entity<SessionRuntime>, cx: &mut Context<Self>) {
        let Some(on) = self.take_queued_worktree(provisional) else { return };
        if let Err(why) = self.move_draft_worktree(runtime, on, cx) {
            crate::baaz_log!("worktree: the queued move {} refused ({why})", if on { "on" } else { "off" });
            let title = if on { "Couldn't move to a worktree" } else { "Couldn't move to the project folder" };
            self.overlays.update(cx, |overlays, cx| overlays.toast(title, why, cx));
        }
    }

    /// The side a worktree move queued on `provisional` asked for, taken.
    pub(super) fn take_queued_worktree(&mut self, provisional: &str) -> Option<bool> {
        match self.open_state.worktree_after_open.take() {
            Some((id, on)) if id == provisional => Some(on),
            other => {
                self.open_state.worktree_after_open = other;
                None
            }
        }
    }

    /// Whether a session other than `id` that can edit has a turn running in
    /// `folder`.: a Read-only session (a reviewer)
    /// edits nothing, so it mixes nothing.
    fn folder_busy_beside(&self, id: &str, folder: &str, cx: &gpui::App) -> bool {
        self.registry.iter_running(self.active.as_ref(), cx).into_iter().any(|other| {
            let other = other.read(cx);
            other.session_id != id && other.workspace_path() == folder && other.mode() != aui_protocol::PermissionMode::DenyUnmatched
        })
    }

    /// Take the shared-folder warning down wherever it
    /// stands once nobody else works in that folder any more. Run when a turn
    /// settles.
    pub(super) fn clear_shared_folder_warnings(&mut self, cx: &mut Context<Self>) {
        for runtime in self.registry.runtimes(self.active.as_ref(), cx) {
            let (id, folder, warned) = {
                let rt = runtime.read(cx);
                (rt.session_id.clone(), rt.workspace_path().to_owned(), rt.shows_shared_folder())
            };
            if warned && !self.folder_busy_beside(&id, &folder, cx) {
                runtime.update(cx, |rt, cx| rt.dismiss_banner(cx));
            }
        }
    }

    /// The shared-folder warning: when `view`'s session
    /// lands in a folder where another session that can edit (not a
    /// Read-only one,) has a turn running, it shows one
    /// banner, once per session. "Run in a worktree" is offered
    /// only where it works: an unsent draft that can move.
    pub(super) fn warn_if_folder_busy(&mut self, view: &Entity<SessionView>, cx: &mut Context<Self>) {
        let runtime = view.read(cx).runtime().clone();
        let (id, folder, reads_only) = {
            let rt = runtime.read(cx);
            (rt.session_id.clone(), rt.workspace_path().to_owned(), rt.mode() == aui_protocol::PermissionMode::DenyUnmatched)
        };
        // A Read-only session has no edits to mix (a reviewer beside its lead).
        if folder.is_empty() || reads_only {
            return;
        }
        if !self.folder_busy_beside(&id, &folder, cx) {
            return;
        }
        // A draft whose lane is still opening (a new session lands here
        // before its open finishes) is offered the move: it can make it the
        // moment the lane is up, and the click checks again. A capture shows
        // the offer as a person would see it; its click refuses.
        let refusal =
            self.worktree_move_refusal(&runtime, true, cx).err().filter(|why| why != STILL_OPENING && why != CAPTURE_NEVER);
        let worktree = refusal.is_none();
        if runtime.update(cx, |rt, cx| rt.warn_shared_folder(worktree, cx)) {
            let offer = refusal.map(|why| format!(" (no worktree offered: {why})")).unwrap_or_default();
            crate::baaz_log!("worktree: {id} opened in {folder}, where another session is working; warned{offer}");
        }
    }

    #[cfg(feature = "probe")]
    /// `worktree:on` / `worktree:off`: [`Self::move_draft_worktree`] on the
    /// open session. Fails when it would do nothing.
    pub(crate) fn step_worktree(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let on = match rest.trim() {
            "on" => true,
            "off" => false,
            other => return Err(format!("worktree wants on or off, not {other:?}")),
        };
        let view = self.active.clone().ok_or("no open session")?;
        let runtime = view.read(cx).runtime().clone();
        self.move_draft_worktree(runtime, on, cx)
    }

    #[cfg(feature = "probe")]
    /// `unarchive:<session_id>`: [`Self::unarchive_session`] (a worktree
    /// member's worktree comes back first). Fails when the id names no
    /// archived row.
    pub(crate) fn step_unarchive(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let id = rest.trim();
        let archived = self.session_list.read(cx).sessions.iter().any(|entry| entry.id == id && entry.archived);
        if !archived {
            return Err(format!("no archived session `{id}`"));
        }
        self.unarchive_session(id.to_owned(), cx);
        Ok(())
    }

    #[cfg(feature = "probe")]
    /// `move-back`: [`Self::move_back_to_root`] on the open session. Fails
    /// when it is not offered there (no worktree, a running turn, or a
    /// provider that cannot resume in the project folder).
    pub(crate) fn step_move_back(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        self.move_back_to_root(cx)
    }

    #[cfg(feature = "probe")]
    /// `worktree-default:on|off`: the current project's default for new
    /// sessions, stored with its other defaults.
    pub(crate) fn step_worktree_default(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let on = match rest.trim() {
            "on" => true,
            "off" => false,
            other => return Err(format!("worktree-default wants on or off, not {other:?}")),
        };
        let id = self.current_project(cx).map(|project| project.id.clone()).ok_or("no current project")?;
        self.set_worktree_default(&id, on, cx)
    }

    /// Set `project`'s worktree default and write the projects file.
    /// `Err` when the project is unknown or already says so.
    pub(crate) fn set_worktree_default(&mut self, project: &str, on: bool, cx: &mut Context<Self>) -> Result<(), String> {
        let changed = self.session_list.update(cx, |list, _| {
            let project = list.projects.projects.iter_mut().find(|candidate| candidate.id == project)?;
            let changed = project.defaults.worktree != on;
            project.defaults.worktree = on;
            Some(changed)
        });
        match changed {
            None => Err(format!("no project `{project}`")),
            Some(false) => Err(format!("the project's worktree default is already {}", if on { "on" } else { "off" })),
            Some(true) => {
                projects::write(&self.session_list.read(cx).projects);
                Ok(())
            }
        }
    }
}

/// What a new worktree's warning says when [`worktrees::lend_dependencies`]
/// left a folder out because its lockfile differs from the project
/// folder's: which, and that the worktree installs its own. `None` when
/// nothing was left out.
pub(crate) fn left_out_line(lent: &worktrees::Lent) -> Option<String> {
    let (folder, lockfile) = lent.skipped.first()?;
    let more = match lent.skipped.len() - 1 {
        0 => String::new(),
        n => format!(" (and {n} more)"),
    };
    Some(format!("{folder}{more} left out: {lockfile} differs from the project folder's. Install it in the worktree."))
}

