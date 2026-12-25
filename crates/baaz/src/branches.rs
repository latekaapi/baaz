//! Branch from here, the app's half: a branch is recorded in
//! baaz.db's `branch` table, nests under its source in the sidebar (the
//! same parent map orchestration's workers use), and counts under the
//! message it started at.
//!
//! Keyed by session id — holders: the `branch` table, `SessionList`'s
//! `worker_leads` (branch → source) and `branch_counts` (source → message →
//! count), each runtime's `branch_counts`.
//!
//! docs/87 18.9: in a git folder, a branch on a provider whose fork can move
//! runs in its own worktree, cut at the turn's checkpoint
//! ([`Harness::branch_into_worktree`]); its session row is tied to the
//! worktree's when it opens there, as any session in a worktree is.

use gpui::{AppContext as _, Context, Entity};

use crate::wire::WireCall as _;

use crate::app::Harness;
use crate::session::SessionRuntime;

/// What a branch's agent is told with its first message:
/// its history names the source session's files, and Claude Code goes on
/// reporting changes to those, so it answered for them and could edit them.
pub(crate) fn branch_folder_note(source: &str, own: &str) -> String {
    format!(
        "This conversation is a branch with its own copy of the project in {own}. \
         The files under {source} named above belong to the original session: do not read or change them, \
         and a reminder that one of them changed is not about your copy. Use the same paths under {own}, where the files are as they were at this point of the conversation."
    )
}

/// What a session's agent is told after its folder changed.
pub(crate) fn moved_folder_note(from: &str, to: &str) -> String {
    format!("This session's folder is now {to}. It was {from}, which the messages above still name: use the same paths under {to}.")
}

/// Where a branch cut into its own worktree starts
/// ([`Harness::branch_into_worktree`]): the user message, the answer turn it
/// holds through, and whether it is an Edit's branch, whose composer takes
/// the message back (A-038).
pub(crate) struct BranchAt {
    pub(crate) message: String,
    pub(crate) through: String,
    pub(crate) edit: bool,
}

impl Harness {
    /// A branch opened (docs/90 10.5: once its fork landed, under the id it
    /// opens as — `open_forked_on_provider`): recorded, nested, counted, and
    /// the fork it opened as kept, so a reopen before its first turn can
    /// open as that fork again (A-018).
    pub(crate) fn branched(&mut self, branch: &str, source: &str, message: &str, fork: Option<provider::ForkSource>, cx: &mut Context<Self>) {
        let (b, s, m) = (branch.to_owned(), source.to_owned(), message.to_owned());
        let at = baaz_core::clock::now_ms() as i64;
        crate::db::run(crate::db::path(), move |opened| {
            if let Err(why) = baaz_core::db::branches::record(&opened.conn, &b, &s, &m, at) {
                crate::baaz_log!("branch: not recorded ({why})");
            }
            if let Some(fork) = fork {
                if let Err(why) = baaz_core::db::branches::keep_fork(&opened.conn, &b, &fork) {
                    crate::baaz_log!("branch: its fork was not kept ({why})");
                }
            }
        });
        self.session_list.update(cx, |list, cx| {
            *list.branch_counts.entry(source.to_owned()).or_default().entry(message.to_owned()).or_insert(0) += 1;
            list.set_worker_lead(branch, source, cx);
        });
        self.push_branch_counts(cx);
    }

    /// docs/87 18.9: cut a worktree at the checkpoint after `through` (the
    /// branch's answer turn) off the UI thread, then fork into it. No
    /// checkpoint for that turn, a folder that is not a git repository, or
    /// git refusing: the branch shares the session's folder instead (git's
    /// refusal is a toast).
    pub(crate) fn branch_into_worktree(
        &mut self,
        runtime: Entity<SessionRuntime>,
        at: BranchAt,
        folder: std::path::PathBuf,
        key: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let BranchAt { message, through, edit } = at;
        let (provider, session) = {
            let rt = runtime.read(cx);
            (rt.provider_kind().as_str().to_owned(), rt.session_id.clone())
        };
        let root = baaz_core::providers::main_repo_root(&folder);
        let project = self.session_list.read(cx).projects.find_by_root(&root).map(|project| project.id.clone());
        let prefix = <crate::layout::Layout as crate::layout::LayoutGlobal>::get(cx).worktree_branch_prefix();
        let state_dir = crate::store::support_dir();
        let through_turn = through.clone();
        let work = move || -> Result<Option<baaz_core::worktrees::Worktree>, String> {
            if !baaz_core::worktrees::in_git_repository(&folder) {
                return Ok(None);
            }
            let key = key.or_else(|| {
                crate::db::read(crate::db::path_in(&state_dir), move |db| crate::db::sessions::read_row(&db.conn, &provider, &session).ok().flatten()).flatten()
            });
            let commit = key
                .and_then(|key| crate::checkpoints::session_refs(&folder, &key))
                .and_then(|refs| refs.get(&crate::checkpoints::component(&through)).and_then(|ends| ends.post.clone()));
            let Some(commit) = commit else {
                crate::baaz_log!("branch: no checkpoint after turn {through}; the branch shares the folder");
                return Ok(None);
            };
            let spec = baaz_core::worktrees::CreateSpec {
                state_dir: &state_dir,
                project_root: &root,
                project_id: project.as_deref(),
                branch_prefix: &prefix,
                name: None,
                base: None,
            };
            baaz_core::worktrees::create_at_checkpoint(&spec, &commit).map(Some)
        };
        self.wire_call(cx, work, move |this, made, cx| {
            let workspace = match made {
                Ok(Some(worktree)) => {
                    let folder = worktree.path.to_string_lossy().into_owned();
                    this.run_worktree_setup_for(worktree, cx);
                    Some(folder)
                }
                Ok(None) => None,
                Err(why) => {
                    crate::baaz_log!("branch: no worktree ({why}); the branch shares the folder");
                    this.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't make a worktree", why, cx));
                    None
                }
            };
            runtime.update(cx, |rt, cx| rt.send_branch(message, through_turn, workspace, edit, cx));
        });
    }

    /// At boot: every recorded branch nests under its source again, and
    /// each source's counts are kept for its view; every session an agent
    /// opened with `session_new` nests under its opener again (the
    /// `opened` table), and every worker under its lead.
    pub(crate) fn load_branches(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let rows = cx
                .background_spawn(async move {
                    crate::db::call(crate::db::path(), |opened| {
                        let all = baaz_core::db::branches::all(&opened.conn).unwrap_or_default();
                        let counts: Vec<(String, Vec<(String, u32)>)> = {
                            let mut sources: Vec<String> = all.iter().map(|(_, s)| s.clone()).collect();
                            sources.sort();
                            sources.dedup();
                            sources.into_iter().map(|s| { let c = baaz_core::db::branches::counts(&opened.conn, &s).unwrap_or_default(); (s, c) }).collect()
                        };
                        let opened_rows = baaz_core::db::opened::all(&opened.conn).unwrap_or_default();
                        // docs/90 12.3: the workers of every task, ended too,
                        // each with its lead and whether an agent opened it.
                        let tasks = crate::db::tasks::load_all(&opened.conn).unwrap_or_default();
                        let workers: Vec<(String, String, bool)> = tasks
                            .iter()
                            .filter_map(|task| Some((task.worker_session.clone()?, task.lead_session.clone(), !task.watched)))
                            .collect();
                        (all, counts, opened_rows, workers, crate::orchestra::marks_by_lead(tasks))
                    })
                    .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let (all, counts, opened_rows, workers, marks) = rows;
                this.registry.orchestra.agent_opened.extend(opened_rows.iter().map(|(session, _)| session.clone()).chain(workers.iter().filter(|(_, _, made)| *made).map(|(worker, ..)| worker.clone())));
                this.session_list.update(cx, |list, cx| {
                    for (source, per) in counts {
                        list.branch_counts.insert(source, per.into_iter().collect());
                    }
                    for (branch, source) in all.into_iter().chain(opened_rows).chain(workers.into_iter().map(|(worker, lead, _)| (worker, lead))) {
                        list.set_worker_lead(&branch, &source, cx);
                    }
                    for (lead, marks) in marks {
                        list.set_task_marks(&lead, marks, cx);
                    }
                });
                // What the last run left waiting is no news (101b item 4).
                crate::attention::Notifier::learn_again(cx);
                this.push_branch_counts(cx);
            });
        })
        .detach();
    }

    /// Each live session's counts, from the list (a view opened after the
    /// boot's read gets them here, on its resubscribe).
    pub(crate) fn push_branch_counts(&mut self, cx: &mut Context<Self>) {
        let runtimes: Vec<Entity<SessionRuntime>> = self.registry.runtimes(self.active.as_ref(), cx);
        for runtime in runtimes {
            let id = runtime.read(cx).session_id.clone();
            let Some(counts) = self.session_list.read(cx).branch_counts.get(&id).cloned() else { continue };
            if runtime.read(cx).folder.branch_counts != counts {
                runtime.update(cx, |rt, cx| {
                    rt.folder.branch_counts = counts;
                    cx.emit(crate::session::RuntimeEvent::Changed);
                });
            }
        }
    }
}

#[cfg(feature = "probe")]
impl Harness {
    /// `branches-fixture[:nongit]` (captures): the open
    /// session's last user message reads "2 branches", with no fork made and
    /// no row written; `:nongit` (docs/87 18.9) also takes the session's
    /// folder as outside git, so the count says the branches share it.
    #[cfg(feature = "probe")]
    pub(crate) fn step_branches_fixture(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let (nongit, origin) = match rest.trim() {
            "" => (false, false),
            "nongit" => (true, false),
            "origin" => (false, true),
            other => return Err(format!("unknown branches-fixture variant `{other}` (try `nongit` or `origin`)")),
        };
        let view = self.active.clone().ok_or("no open session")?;
        let runtime = view.read(cx).runtime().clone();
        // docs/90 10.5: this session drawn as a branch of another listed
        // session, cut at its first message: its first row.
        if origin {
            let id = runtime.read(cx).session_id.clone();
            let source = self.session_list.read(cx).sessions.iter().find(|entry| entry.id != id && entry.turns > 0 && !entry.label.trim().is_empty()).map(|entry| entry.id.clone()).ok_or("no other session to branch from")?;
            let turn_label = runtime.read(cx).fork_turns().last().map(|(_, label, _)| label.clone()).ok_or("the session has no finished turn")?;
            let origin = crate::session::ForkOrigin { source, turn_label, ..Default::default() };
            runtime.update(cx, |rt, cx| rt.show_branch_origin(&origin, cx));
            return Ok(());
        }
        let last_user = runtime.read(cx).last_user_turn_id().ok_or("the session has no user message")?;
        runtime.update(cx, |rt, cx| {
            rt.folder.branch_counts.insert(last_user, 2);
            if nongit {
                rt.folder.set_branches_share_folder_for_capture();
            }
            cx.emit(crate::session::RuntimeEvent::Changed);
        });
        Ok(())
    }
}
