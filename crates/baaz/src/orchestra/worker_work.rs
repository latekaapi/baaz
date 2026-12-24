//! Blocking worktree, verdict and landing operations for worker tasks.

use baaz_core::tasks::{self as core, Code, Refusal, Status, Task};
use mcp_bridge::names;
use serde_json::{json, Value};

use super::{now, with_db};

/// How long a check may run before it fails.
const CHECK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(600);

/// How a worker's last turn ended: its last words, and why it failed when
/// it did.
#[derive(Default)]
pub(crate) struct Ended {
    /// The last text it wrote.
    pub reply: Option<String>,
    /// The turn's error.
    pub failed: Option<String>,
}

/// The caller's task, as a worker: from the bridge's session.
/// A worker of an earlier attempt is a stale generation.
pub(super) fn worker_task(caller: String) -> Result<Task, Refusal> {
    with_db(move |conn| -> Result<Task, Refusal> {
        if let Some(task) = crate::db::tasks::for_worker(conn, &caller).ok().flatten() {
            return Ok(task);
        }
        let all = crate::db::tasks::load_all(conn).unwrap_or_default();
        if let Some(task) = all.iter().find(|t| t.past_workers.iter().any(|past| past.key().1 == caller)) {
            return Err(Refusal::new(Code::StaleGeneration, format!("task {} was retried; this session ran an earlier attempt", task.id)));
        }
        Err(Refusal::new(Code::NotFound, "this session was not given a task"))
    })
    .unwrap_or_else(|| Err(Refusal::new(Code::WrongState, "Baaz's database is not open")))
}


/// docs/90 5.6: a task that ended Stopped or failed lets go of
/// its worktree at once when nothing was committed on it
/// ([`baaz_core::worktrees::release_ended_task`]); one with commits is kept
/// until its lead is archived ([`archive_lead_task_worktrees`]). Blocking.
pub(crate) fn release_task_worktree(state_dir: &std::path::Path, task: &Task) {
    if !matches!(task.status, Status::Stopped | Status::Failed) {
        return;
    }
    let Some(folder) = task.worktree.as_deref() else { return };
    let Some(worktree) = baaz_core::worktrees::by_path(state_dir, std::path::Path::new(folder)) else { return };
    match baaz_core::worktrees::one_at_a_time(|| baaz_core::worktrees::release_ended_task(state_dir, &worktree, &task.id)) {
        Ok(released) => crate::baaz_log!("orchestra: {} ended ({}); its worktree {released:?}", task.id, task.status.as_str()),
        Err(why) => crate::baaz_log!("orchestra: {} ended; its worktree stays ({why})", task.id),
    }
}

/// docs/90 5.10: at launch, every live task worktree (`task-…`)
/// left behind is let go by 5.6's rules: its task gone → removed when
/// nothing was committed on it, else archived (work saved, folder gone and
/// unlocked, branch kept); its task Stopped or failed → released
/// ([`release_task_worktree`]: kept only while it holds commits); a settled
/// task whose lead is archived (`archived_leads`) → archived. A running or
/// passed task's worktree stays. Returns how many went. Blocking.
pub(crate) fn sweep_task_worktrees(state_dir: &std::path::Path, tasks: &[Task], archived_leads: &std::collections::HashSet<String>) -> usize {
    let mut gone = 0;
    for worktree in baaz_core::worktrees::live_rows(state_dir).into_iter().filter(|w| w.name.starts_with("task-")) {
        let folder = worktree.path.to_string_lossy();
        let owner = tasks.iter().find(|t| t.worktree.as_deref() == Some(folder.as_ref()));
        let went = match owner {
            None => baaz_core::worktrees::one_at_a_time(|| {
                let key = worktree.name.clone();
                match baaz_core::worktrees::release_ended_task(state_dir, &worktree, &key)? {
                    baaz_core::worktrees::Released::Removed => Ok(true),
                    baaz_core::worktrees::Released::Kept => baaz_core::worktrees::archive(state_dir, &worktree, &key).map(|_| true),
                }
            }),
            Some(task) if task.status.settled() && archived_leads.contains(&task.lead_session) => {
                archive_lead_task_worktrees(state_dir, std::slice::from_ref(task));
                Ok(!worktree.path.exists())
            }
            Some(task) if matches!(task.status, Status::Stopped | Status::Failed) => {
                release_task_worktree(state_dir, task);
                Ok(!worktree.path.exists())
            }
            Some(_) => Ok(false),
        };
        match went {
            Ok(true) => {
                crate::baaz_log!("orchestra: swept the stale task worktree {}", worktree.path.display());
                gone += 1;
            }
            Ok(false) => {}
            Err(why) => crate::baaz_log!("orchestra: the task worktree {} stays ({why})", worktree.path.display()),
        }
    }
    gone
}

/// docs/90 5.6: the lead sessions `leads` were archived: every settled task
/// of theirs that still has a worktree has it archived (work saved to a
/// ref, folder removed and unlocked, branch kept). Blocking.
pub(crate) fn archive_lead_task_worktrees(state_dir: &std::path::Path, tasks: &[Task]) {
    for task in tasks.iter().filter(|t| t.status.settled()) {
        let Some(folder) = task.worktree.as_deref() else { continue };
        let Some(worktree) = baaz_core::worktrees::by_path(state_dir, std::path::Path::new(folder)) else { continue };
        if let Err(why) = baaz_core::worktrees::one_at_a_time(|| baaz_core::worktrees::archive(state_dir, &worktree, &task.id)) {
            crate::baaz_log!("orchestra: {}'s worktree stays after its lead was archived ({why})", task.id);
        }
    }
}

/// Cut a writer's worktree from its lead's current state (docs/90 5.1,
/// D18): the lead folder's `HEAD` plus a snapshot of its uncommitted work
/// ([`baaz_core::worktrees::lead_state`]), never `origin`. Sets the task's
/// `worktree` and `base` (the snapshot: what the done-check and `task_land`
/// measure from), gives it a copy-on-write clone of the lead's installed
/// dependencies (docs/90 5.10, 5.11, [`baaz_core::worktrees::lend_dependencies`])
/// and returns the worktree with the tool result's account of what was
/// carried, what was left out and what was cloned (or linked). Blocking.
pub(crate) fn cut_writer_worktree(task: &mut Task, state_dir: &std::path::Path, root: &std::path::Path, project: Option<&str>, prefix: &str) -> Result<(baaz_core::worktrees::Worktree, Value), String> {
    let lead = baaz_core::worktrees::lead_state(root)?;
    let short: String = task.id.trim_start_matches("task-").chars().take(8).collect();
    let worktree = baaz_core::worktrees::create(&baaz_core::worktrees::CreateSpec {
        state_dir,
        project_root: root,
        project_id: project,
        branch_prefix: prefix,
        name: Some(&format!("task-{short}")),
        base: Some(&lead.commit),
    })?;
    task.worktree = Some(worktree.path.to_string_lossy().into_owned());
    task.base = Some(worktree.base.clone());
    // docs/90 5.10, 5.11: the worker (and Baaz's check)
    // find the lead's installed dependencies there, never a missing tool,
    // as a clone of its own that it may write into.
    let lent = baaz_core::worktrees::lend_dependencies(root, &worktree.path);
    let skipped: Vec<Value> = lead.skipped.iter().map(|(path, why)| json!({"path": path, "why": why})).collect();
    let mut carried = json!({
        "branch": worktree.branch,
        "from": lead.head,
        "carried": lead.carried,
        "skipped": skipped,
        "note": if lead.carried.is_empty() { "cut from this folder's HEAD; there was no uncommitted work to carry" } else { "cut from this folder's HEAD plus its uncommitted work (carried); the worker is judged and landed only on what it changes after that" },
    });
    if lead.skipped_more > 0 {
        carried["skipped_more"] = json!(lead.skipped_more);
    }
    if !lent.cloned.is_empty() {
        carried["dependencies"] = json!({"cloned_from_this_folder": lent.cloned, "note": "the installed dependencies are a copy of this folder's, the worker's own to write into; do not install them again"});
    }
    if !lent.linked.is_empty() {
        carried["dependencies"]["linked_from_this_folder"] = json!(lent.linked);
        carried["dependencies"]["linked_note"] = json!("these could not be copied here, so they are links to this folder's: a write there changes this folder's");
    }
    Ok((worktree, carried))
}

/// What a writer itself changed, for its scope: the
/// paths changed since its base (the lead's snapshot, 5.1) — or, when the
/// lead's branch has moved on and the worker took it in, since the
/// merge-base with it — less every path whose content in the worker's
/// `HEAD` equals the lead folder's (its `HEAD` or its file on disk): a
/// baseline the worker carried, or one the lead committed after the cut,
/// never counts. `lead` is the lead's folder; `None` skips both. Blocking.
pub(crate) fn own_changes(task: &Task, base: &str, lead: Option<&std::path::Path>) -> Vec<String> {
    let git = |args: &[&str]| task_git(task, args);
    let lead_head = lead.and_then(|lead| lead_git(lead, &["rev-parse", "--verify", "HEAD^{commit}"]));
    let mut from = base.to_owned();
    if let Some(lead_head) = &lead_head {
        if let Some(meet) = git(&["merge-base", "HEAD", lead_head]) {
            // The lead moved on and the worker's branch holds that: measure
            // from where the two meet, never from behind it.
            if meet != from && git(&["merge-base", "--is-ancestor", &from, &meet]).is_some() {
                from = meet;
            }
        }
    }
    let changed: Vec<String> = git(&["diff", "--name-only", "--no-renames", &format!("{from}..HEAD")]).map(|s| s.lines().map(str::to_owned).collect()).unwrap_or_default();
    let Some(lead) = lead else { return changed };
    changed
        .into_iter()
        .filter(|path| {
            let mine = git(&["rev-parse", "--verify", "--quiet", &format!("HEAD:{path}")]);
            let in_lead_head = lead_head.as_ref().and_then(|head| lead_git(lead, &["rev-parse", "--verify", "--quiet", &format!("{head}:{path}")]));
            let on_disk = lead.join(path);
            let in_lead_files = if on_disk.is_file() { lead_git(lead, &["hash-object", "--", path]) } else { None };
            let same = match &mine {
                Some(blob) => in_lead_head.as_ref() == Some(blob) || in_lead_files.as_ref() == Some(blob),
                // Deleted by the worker: the lead has it nowhere either.
                None => in_lead_head.is_none() && !on_disk.exists(),
            };
            !same
        })
        .collect()
}

/// `git <args>` in the lead's folder: trimmed output, `None` on failure.
fn lead_git(lead: &std::path::Path, args: &[&str]) -> Option<String> {
    baaz_core::git_ops::run_git(lead, args, baaz_core::git_ops::READ_TIMEOUT).ok().map(|text| text.trim().to_owned())
}

/// The verdict on `task` (blocking): the task with its new status and
/// verdict, and — for the one automatic fix-up — the message to its worker.
/// Its scope is judged on what the worker itself changed ([`own_changes`];
/// `lead` is the lead's folder). `check` is what it runs, or why it may not
/// (the project check supplied by the caller).
pub(crate) fn judge(mut task: Task, lead: Option<&std::path::Path>, check: Result<baaz_core::checks::Check, String>) -> (Task, Option<String>) {
    let at = now();
    let _ = task.move_to(Status::Checking, at);
    if !task.role.writes() {
        let reviewer_ok = task.report.is_some();
        let lines: Vec<Value> = task.criteria.iter().map(|c| core::criterion_line(c, None, None, Some(reviewer_ok))).collect();
        task.verdict = Some(json!({"passed": reviewer_ok, "by": "the report", "criteria": lines}));
        let _ = task.move_to(if reviewer_ok { Status::Passed } else { Status::Failed }, at);
        return (task, None);
    }
    let folder = task.worktree.clone().unwrap_or_default();
    let dir = std::path::Path::new(&folder);
    let git = |args: &[&str]| task_git(&task, args);
    let base = task.base.clone().unwrap_or_else(|| "HEAD~1".into());
    let commits = commits_of(&task);
    let dirty = git(&["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
    let changed: Vec<String> = git(&["diff", "--name-only", &format!("{base}..HEAD")]).map(|s| s.lines().map(str::to_owned).collect()).unwrap_or_default();
    let (check, not_agreed) = match check {
        Ok(check) => (check, None),
        Err(why) => (baaz_core::checks::detect(dir), Some(why)),
    };
    let own = own_changes(&task, &base, lead);
    let out_of_scope: Vec<String> = if task.scope.is_empty() { Vec::new() } else { own.iter().filter(|f| !task.scope.iter().any(|s| f.starts_with(s.as_str()))).cloned().collect() };
    let check_files: Vec<String> = own.iter().filter(|f| touches_check(&check, f)).cloned().collect();
    let mut failures: Vec<String> = Vec::new();
    if commits == 0 {
        failures.push(if dirty { "the work is not committed".into() } else { "there is no commit".into() });
    }
    if !out_of_scope.is_empty() {
        failures.push(format!("files outside the task's scope changed: {}", out_of_scope.join(", ")));
    }
    let (passed, tail, environment) = if commits == 0 {
        (false, String::new(), None)
    } else if let Some(why) = not_agreed {
        (false, String::new(), Some(why))
    } else {
        match &check {
            baaz_core::checks::Check::Command(command) => run_task_check(dir, command, lead),
            baaz_core::checks::Check::Parse => match baaz_core::checks::parse_files(dir, &changed) {
                Ok(()) => (true, String::new(), None),
                Err(why) => (false, why, None),
            },
        }
    };
    // A check that fails where the project's setup did not run says
    // nothing about the worker's change: Baaz's, like one that could not run.
    let environment = match (&task.setup_problem, environment) {
        (Some(problem), None) if commits > 0 && !passed => Some(format!("the project's setup did not run in this worktree ({problem})")),
        (_, environment) => environment,
    };
    // A check that could not run (a missing tool or dependency folder) is
    // Baaz's, never the worker's to fix.
    if commits > 0 && !passed && environment.is_none() {
        failures.push(format!("{} failed", check.describe()));
    }
    let short_tail: String = tail.lines().rev().take(30).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    let claims: Vec<core::Claim> = task.report.as_ref().and_then(|r| r.get("criteria")).and_then(|c| serde_json::from_value(c.clone()).ok()).unwrap_or_default();
    let matched = core::match_claims(&task.criteria, &claims).unwrap_or_else(|_| vec![None; task.criteria.len()]);
    let ok = failures.is_empty() && environment.is_none();
    // A check that could not run proves nothing either way.
    let lines: Vec<Value> = task.criteria.iter().zip(&matched).map(|(c, claim)| core::criterion_line(c, claim.as_ref(), environment.is_none().then_some(ok), None)).collect();
    task.verdict = Some(json!({
        "passed": ok,
        "check": check.describe(),
        "commits": commits,
        "failures": failures,
        "check_files_touched": check_files,
        "tail": if ok { Value::Null } else { json!(short_tail) },
        "criteria": lines,
    }));
    if let (Some(verdict), Some(cause)) = (task.verdict.as_mut(), &environment) {
        verdict["cause"] = json!(cause);
        verdict["environment"] = json!(format!("Baaz could not run {} where the worker's change is: {cause}. This is Baaz's, not the worker's work.", check.describe()));
    }
    if ok {
        let _ = task.move_to(Status::Passed, at);
        return (task, None);
    }
    // Only the worker's own failures go back to it; one that is only
    // Baaz's needs the person (or the lead) instead.
    if task.fixups == 0 && !failures.is_empty() {
        task.fixups = 1;
        task.prodded = None;
        let _ = task.move_to(Status::Running, at);
        let tail_block = if short_tail.is_empty() { String::new() } else { format!("\nThe end of the check's output:\n```\n{short_tail}\n```") };
        let message = baaz_core::origin::from_baaz(&format!("Baaz checked your work and it is not done yet:\n- {}{tail_block}\nFix it, commit, and call report again.", failures.join("\n- ")));
        return (task, Some(message));
    }
    let _ = task.move_to(Status::NeedsYou, at);
    (task, None)
}

/// Run a writer's check `command` in its worktree `dir`: one at a time per project ([`baaz_core::checks::one_at_a_time`]),
/// with the lead folder's installed dependencies cloned in first
/// ([`baaz_core::worktrees::lend_dependencies`]; 5.11). A failure that is the
/// environment's ([`baaz_core::checks::environment_cause`]) is Baaz's: when
/// lending anything fixes it, the check runs once more; otherwise the
/// cause comes back as the third value, for the verdict and never for the
/// worker. Blocking.
pub(crate) fn run_task_check(dir: &std::path::Path, command: &str, lead: Option<&std::path::Path>) -> (bool, String, Option<String>) {
    // The worktree's variables, as its worker's own session has them.
    let env = baaz_core::worktrees::env_for_folder(&crate::store::support_dir(), dir);
    baaz_core::checks::one_at_a_time(dir, || {
        let lend = || lead.map(|lead| baaz_core::worktrees::lend_dependencies(lead, dir)).unwrap_or_default();
        lend();
        let outcome = baaz_core::checks::run(dir, command, CHECK_DEADLINE, &env);
        let Some(cause) = baaz_core::checks::environment_cause(&outcome) else { return (outcome.passed, outcome.tail, None) };
        crate::baaz_log!("orchestra: the check in {} could not run ({cause}); Baaz's, not the worker's", dir.display());
        if lend().is_empty() {
            return (false, outcome.tail, Some(cause));
        }
        let again = baaz_core::checks::run(dir, command, CHECK_DEADLINE, &env);
        let cause = baaz_core::checks::environment_cause(&again);
        (again.passed, again.tail, cause)
    })
}

/// `git <args>` in `task`'s worktree: its trimmed output, `None` on a
/// failure. Blocking.
fn task_git(task: &Task, args: &[&str]) -> Option<String> {
    let folder = task.worktree.clone().unwrap_or_default();
    lead_git(std::path::Path::new(&folder), args)
}

/// The commit a task's branch stands at. Blocking.
pub(super) fn tip_of(task: &Task) -> Option<String> {
    task_git(task, &["rev-parse", "HEAD"]).filter(|tip| !tip.is_empty())
}

/// The commits a writer made since its worktree was cut. Blocking.
pub(super) fn commits_of(task: &Task) -> u32 {
    let base = task.base.clone().unwrap_or_else(|| "HEAD~1".into());
    task_git(task, &["rev-list", "--count", &format!("{base}..HEAD")]).and_then(|n| n.parse::<u32>().ok()).unwrap_or(0)
}

/// docs/90 2.7 (D6): a worker that ended a turn without `report` after
/// Baaz's prod. Its last reply (`reply`) is its report and goes through the
/// same check ([`judge`]); a writer with no commit stops instead, "Stopped
/// without reporting" — never read as Reported. `Some(task)` with the check
/// still to run (status Reported), or the settled task (Stopped). a
/// worker whose turns failed needs the person, with the reason, and a
/// reviewer that said nothing stopped: an empty reply was taken as its
/// report, and a review that never ran read "Passed". Blocking.
pub(crate) fn settle_unreported(mut task: Task, ended: Ended, at: i64) -> Task {
    task.prodded = None;
    if let Some(error) = ended.failed {
        task.verdict = Some(json!({"needs_you": format!("the worker's turns failed: {}", error.lines().next().unwrap_or_default())}));
        let _ = task.move_to(Status::NeedsYou, at);
        return task;
    }
    let reply = ended.reply.unwrap_or_default();
    let nothing = if task.role.writes() { (commits_of(&task) == 0).then_some("it stopped without calling report, and made no commit") } else { reply.trim().is_empty().then_some("it stopped without calling report, and said nothing") };
    if let Some(why) = nothing {
        let lines: Vec<Value> = task.criteria.iter().map(|c| core::criterion_line(c, None, None, None)).collect();
        task.verdict = Some(json!({"passed": false, "stopped_without_reporting": true, "failures": [why], "criteria": lines}));
        let _ = task.move_to(Status::Stopped, at);
        return task;
    }
    task.report = Some(json!({"result": reply, "criteria": [], "taken_from_reply": true}));
    let _ = task.move_to(Status::Reported, at);
    task
}

/// Whether a changed file is one the check itself runs from (flagged in
/// the verdict: a worker could make a check pass by editing it).
fn touches_check(check: &baaz_core::checks::Check, file: &str) -> bool {
    let baaz_core::checks::Check::Command(command) = check else { return false };
    let first = command.split_whitespace().next().unwrap_or_default();
    file == ".baaz/project.toml"
        || (["npm", "pnpm", "yarn", "bun"].contains(&first) && file == "package.json")
        || (first == "make" && file == "Makefile")
        || first.trim_start_matches("./") == file
}

/// `task_land`'s stop on the person's uncommitted files: the files, and the two ways on the lead offers the person.
pub(crate) fn land_overlap(task: &str, paths: &[String]) -> Value {
    json!({
        "task": task,
        "refused": format!("the person has uncommitted edits in files this task also changed: {}", paths.join(", ")),
        "overlapping": paths,
        "next": "Ask the person which they want (in your reply); never copy, apply or merge the change by hand.",
        "choices": [
            {"choice": "commit_or_stash_first", "say": format!("Commit or stash your own edits to {}, then I land the whole change.", paths.join(", ")), "then": format!("{} again with the same tasks", names::TASK_LAND)},
            {"choice": "land_without", "say": format!("Land the rest now and leave the worker's change to {} on its branch; your edits stay as they are.", paths.join(", ")), "then": {"tool": names::TASK_LAND, "tasks": [task], "skip_paths": paths}},
        ],
    })
}

/// Plan 101 F1: a land's row names the landed files that differ from the
/// commit it just made, as the folder holds them now.
fn left_modified_note(mut row: Value, left: &[String]) -> Value {
    if !left.is_empty() {
        row["left_modified"] = json!(left);
        row["left_modified_note"] = json!("these landed files differ in the folder from what was just committed (an edit saved while the check ran, or something put a file back). Nothing was touched: tell the person, and never commit them without looking");
    }
    row
}

pub(super) fn land_tasks(
    ids: Vec<String>,
    lead: &str,
    root: &std::path::Path,
    skip: &[String],
    check: baaz_core::checks::Check,
    taken: super::landing::Taken,
) -> Result<Value, Refusal> {
    let tasks = with_db(move |conn| ids.into_iter().map(|id| crate::db::tasks::load(conn, &id).ok().flatten().ok_or(id)).collect::<Vec<_>>()).unwrap_or_default();
    let state_dir = crate::store::support_dir();
    let mut items = Vec::new();
    let mut found = Vec::new();
    for task in tasks {
        let task = task.map_err(|id| Refusal::new(Code::NotFound, format!("no task {id}")))?;
        if task.lead_session != lead {
            return Err(Refusal::new(Code::NotYours, format!("task {} is another session's", task.id)));
        }
        // Plan 101 F3: work the person took on the card lands only while it
        // still waits on them, as it stood when they said yes; a task the
        // lead retried or stopped since does not, nor one with a newer
        // commit (the land itself refuses that).
        let took = task.status == Status::NeedsYou && taken.contains_key(&task.id);
        let ready = took || task.status == Status::Passed || (task.watched && matches!(task.status, Status::Reported | Status::Passed));
        if !ready {
            return Err(Refusal::new(Code::WrongState, format!("task {} is {}; passed work lands, and work that came back without passing when the person says yes on Baaz's card", task.id, task.status.as_str())));
        }
        let Some(folder) = task.worktree.clone() else {
            return Err(Refusal::new(Code::WrongState, format!("task {} has no branch of its own to land (it worked in the project folder)", task.id)));
        };
        let worktree = baaz_core::worktrees::by_path(&state_dir, std::path::Path::new(&folder));
        let branch = worktree.as_ref().map(|w| w.branch.clone()).or_else(|| baaz_core::git_ops::read_tree(std::path::Path::new(&folder)).map(|g| g.branch)).unwrap_or_default();
        items.push(baaz_core::land::Item { task_id: task.id.clone(), branch, base: task.base.clone(), worktree, accepted: took.then(|| taken[&task.id].clone().unwrap_or_default()) });
        found.push(task);
    }
    // A check Baaz found by itself whose tool is not on this Mac
    // would refuse every land: each task passed its own.
    let missing = baaz_core::checks::missing_tool(&check, root);
    let check = if missing.is_some() { baaz_core::checks::Check::Parse } else { check };
    let steps = baaz_core::land::land_skipping(&state_dir, root, &items, skip, &check, CHECK_DEADLINE);
    let landed: Vec<String> = steps.iter().filter_map(|s| match s { baaz_core::land::Step::Landed { task_id, .. } | baaz_core::land::Step::LandedWithout { task_id, .. } => Some(task_id.clone()), _ => None }).collect();
    let at = now();
    let unproven: Vec<String> = items.iter().filter(|item| item.accepted.is_some()).map(|item| item.task_id.clone()).collect();
    with_db(move |conn| {
        for mut task in found.into_iter().filter(|t| landed.contains(&t.id)) {
            if task.watched && task.status == Status::Reported || taken.contains_key(&task.id) {
                task.status = Status::Passed;
            }
            // A refused move (a task already landed) is a no-op by design
            // (`Task::move_to` keeps the status); the save still records
            // the `Passed` set above.
            let _ = task.move_to(Status::Landed, at);
            super::save_task(conn, &task);
        }
    });
    let rows: Vec<Value> = steps
        .iter()
        .map(|step| match step {
            baaz_core::land::Step::Landed { task_id, branch, saved, left_modified } if unproven.contains(task_id) => {
                left_modified_note(json!({"task": task_id, "landed": branch, "saved_as": saved, "note": "the person landed it though its check had not passed; say so, and never call it checked"}), left_modified)
            }
            baaz_core::land::Step::Landed { task_id, branch, saved, left_modified } => left_modified_note(json!({"task": task_id, "landed": branch, "saved_as": saved}), left_modified),
            baaz_core::land::Step::LandedWithout { task_id, branch, saved, skipped, left_modified } => left_modified_note(json!({"task": task_id, "landed": branch, "saved_as": saved, "left_on_branch": skipped, "note": format!("landed without {}: the worker's change to those files stays on {branch}; the person's edits there are untouched", skipped.join(", "))}), left_modified),
            baaz_core::land::Step::Overlap { task_id, paths } => land_overlap(task_id, paths),
            baaz_core::land::Step::Conflict { task_id, files } => json!({"task": task_id, "conflict": files, "note": "stopped; nothing was resolved and the change stays on the task's branch. Ask the person how to go on; never apply it by hand"}),
            baaz_core::land::Step::CheckFailed { task_id, tail, kept } if kept.is_empty() => json!({"task": task_id, "check_failed": check.describe(), "tail": tail}),
            baaz_core::land::Step::CheckFailed { task_id, tail, kept } => json!({"task": task_id, "check_failed": check.describe(), "tail": tail, "edited_meanwhile": kept, "note": "nothing was committed. The person edited these files while the check ran, so they were left as they are, with the task's change still in them. Tell the person"}),
            baaz_core::land::Step::Refused { task_id, why } => json!({"task": task_id, "refused": why}),
        })
        .collect();
    let mut answer = json!({"steps": rows, "check": check.describe()});
    if let Some(tool) = missing {
        answer["check_note"] = json!(format!("{tool} is not installed here, so the project's own tests did not run after the land; say so"));
    }
    Ok(answer)
}

#[cfg(test)]
use baaz_core::tasks::{Budget, Role};

/// [`judge`] with the check the task names, else the one its folder has.
#[cfg(test)]
fn judge_found(task: Task, lead: Option<&std::path::Path>) -> (Task, Option<String>) {
    let found = task.check.clone().map(baaz_core::checks::Check::Command);
    let check = found.unwrap_or_else(|| baaz_core::checks::detect(std::path::Path::new(&task.worktree.clone().unwrap_or_default())));
    judge(task, lead, Ok(check))
}

#[cfg(test)]
mod writer_base_tests {
    use crate::orchestra::wake_text;
    use super::*;
    use std::path::Path;

    #[test]
    fn overlap_reply_names_the_catalog_landing_tool() {
        let paths = ["changed.txt".to_owned()];
        let reply = land_overlap("task-1", &paths);
        assert_eq!(reply["choices"][0]["then"], format!("{} again with the same tasks", names::TASK_LAND));
        assert_eq!(reply["choices"][1]["then"], json!({
            "tool": names::TASK_LAND, "tasks": ["task-1"], "skip_paths": paths,
        }));
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").current_dir(dir).args(args).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// docs/90 5.1: a writer is cut from its dirty lead's snapshot;
    /// `task.base` is that snapshot (what the done-check and `task_land`
    /// measure from), and the delegate answer lists what was carried and
    /// what was left out.
    #[test]
    fn a_writers_base_is_the_snapshot_of_its_dirty_lead() {
        let dir = std::env::temp_dir().join(format!("baaz-writer-base-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lead")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let (root, state) = (dir.join("lead"), dir.join("state"));
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.email", "t@example.invalid"]);
        git(&root, &["config", "user.name", "T"]);
        std::fs::write(root.join(".gitignore"), "dist/\n").unwrap();
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", "first"]);
        let head = git(&root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("plan.md"), "the approved plan\n").unwrap();
        std::fs::create_dir_all(root.join("dist")).unwrap();
        std::fs::write(root.join("dist/out.js"), "built\n").unwrap();

        let mut task = queued_writer();
        let (worktree, carried) = cut_writer_worktree(&mut task, &state, &root, None, "baaz/").expect("cut");
        let base = task.base.clone().expect("a base");
        assert_ne!(base, head, "the base is a snapshot, not HEAD");
        assert_eq!(git(&root, &["rev-parse", &format!("{base}^")]), head);
        assert_eq!(worktree.base, base);
        assert_eq!(task.worktree.as_deref(), Some(worktree.path.to_string_lossy().as_ref()));
        assert_eq!(std::fs::read_to_string(worktree.path.join("plan.md")).unwrap(), "the approved plan\n", "the worker sees the approved plan");
        assert_eq!(carried["carried"], json!(["plan.md"]));
        assert_eq!(carried["skipped"], json!([{"path": "dist/", "why": "ignored"}]));
        assert_eq!(carried["from"], json!(head));
        baaz_core::db::close(baaz_core::db::path_in(&state));
        let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", &worktree.path.to_string_lossy()]).output();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 5.6: a stopped task with nothing committed lets go
    /// of its worktree at once; one with commits keeps it until its lead is
    /// archived; afterwards `git worktree list` shows only main.
    #[test]
    fn a_stopped_tasks_worktree_goes_unless_it_holds_commits() {
        let dir = std::env::temp_dir().join(format!("baaz-task-release-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lead")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let (root, state) = (dir.join("lead"), dir.join("state"));
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", "first"]);
        let worktrees = || git(&root, &["worktree", "list", "--porcelain"]).lines().filter(|l| l.starts_with("worktree ")).count();

        let mut idle = Task { id: "task-idle0000".into(), ..queued_writer() };
        let (made, _) = cut_writer_worktree(&mut idle, &state, &root, None, "baaz/").expect("cut");
        idle.status = Status::Stopped;
        release_task_worktree(&state, &idle);
        assert!(!made.path.exists(), "nothing committed: removed at once");

        let mut worked = Task { id: "task-work0000".into(), ..queued_writer() };
        let (made, _) = cut_writer_worktree(&mut worked, &state, &root, None, "baaz/").expect("cut");
        std::fs::write(made.path.join("b.txt"), "work\n").unwrap();
        git(&made.path, &["add", "-A"]);
        git(&made.path, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", "work"]);
        worked.status = Status::Stopped;
        release_task_worktree(&state, &worked);
        assert!(made.path.exists(), "commits: kept");
        assert_eq!(worktrees(), 2);
        archive_lead_task_worktrees(&state, &[worked]);
        assert!(!made.path.exists(), "the lead's archive removes it");
        assert_eq!(worktrees(), 1, "only main afterwards");
        assert!(!git(&root, &["branch", "--list", &made.branch]).is_empty(), "its branch is kept");
        baaz_core::db::close(baaz_core::db::path_in(&state));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A lead repo whose git-ignored `node_modules` holds the tool its
    /// check calls (`faketest`), and a state dir beside it.
    fn lead_with_dependencies(tag: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("baaz-deps-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lead/node_modules/.bin")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let (root, state) = (dir.join("lead"), dir.join("state"));
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "node_modules/\ntarget/\n").unwrap();
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", "first"]);
        let tool = root.join("node_modules/.bin/faketest");
        std::fs::write(&tool, "#!/bin/sh\necho 'tests pass'\n").unwrap();
        std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        (dir, root, state)
    }

    fn worked(task: &mut Task, folder: &Path) {
        std::fs::write(folder.join("b.txt"), "work\n").unwrap();
        git(folder, &["add", "-A"]);
        git(folder, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", "work"]);
        task.status = Status::Reported;
        task.worker_session = Some("w".into());
        task.report = Some(json!({"result": "done"}));
    }

    /// docs/90 5.10, 5.11: a writer's worktree gets a
    /// clone of its own of the lead's installed dependencies at the cut
    /// (and again at the check, when they went), so Baaz's check finds the
    /// tool and the worker's writes there never reach the lead's folder;
    /// never the build output.
    #[test]
    fn a_writers_check_runs_with_the_leads_dependencies() {
        let (dir, root, state) = lead_with_dependencies("found");
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        let mut task = queued_writer();
        let (worktree, carried) = cut_writer_worktree(&mut task, &state, &root, None, "baaz/").expect("cut");
        assert_eq!(carried["dependencies"]["cloned_from_this_folder"], json!(["node_modules"]), "the answer says what was cloned");
        assert!(carried["dependencies"].get("linked_from_this_folder").is_none(), "nothing linked on APFS: {carried}");
        assert!(worktree.path.join("node_modules/.bin/faketest").exists(), "cloned at the cut");
        assert!(!worktree.path.join("node_modules/.bin").symlink_metadata().unwrap().file_type().is_symlink(), "the worker's own, not a link");
        std::fs::write(worktree.path.join("node_modules/.bin/scratch"), "x").unwrap();
        assert!(!root.join("node_modules/.bin/scratch").exists(), "a write in the clone never reaches the lead");
        assert!(!worktree.path.join("target").exists(), "build output is never lent");
        // The worker removed them: the check clones them again.
        std::fs::remove_dir_all(worktree.path.join("node_modules")).unwrap();
        worked(&mut task, &worktree.path);
        task.check = Some("PATH=node_modules/.bin:$PATH faketest".into());
        let (judged, fixup) = judge_found(task, Some(&root));
        assert_eq!(judged.status, Status::Passed, "{:?}", judged.verdict);
        assert_eq!(fixup, None);
        assert_eq!(git(&worktree.path, &["status", "--porcelain"]), "", "the cloned folder leaves the worktree clean");
        assert!(worktree.path.join("node_modules/.bin/faketest").exists(), "cloned again at the check");
        baaz_core::db::close(baaz_core::db::path_in(&state));
        let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", &worktree.path.to_string_lossy()]).output();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 5.10: a check that cannot run where the worker's
    /// change is (a tool nobody installed) is Baaz's: the worker is never
    /// told to fix it (no fix-up message, its one fix-up kept), the task
    /// needs the person, and the lead hears it is not the worker's.
    #[test]
    fn a_missing_tool_is_baazs_and_never_the_workers_to_fix() {
        let (dir, root, state) = lead_with_dependencies("missing");
        let mut task = queued_writer();
        let (worktree, _) = cut_writer_worktree(&mut task, &state, &root, None, "baaz/").expect("cut");
        worked(&mut task, &worktree.path);
        task.check = Some("no-such-tool-baaz-test run".into());
        let (judged, fixup) = judge_found(task, Some(&root));
        assert_eq!(fixup, None, "nothing goes to the worker");
        assert_eq!(judged.fixups, 0, "its one fix-up turn is still its own");
        assert_eq!(judged.status, Status::NeedsYou);
        let verdict = judged.verdict.clone().unwrap();
        assert_eq!(verdict["failures"], json!([]), "no failure is the worker's: {verdict}");
        assert!(verdict["environment"].as_str().is_some_and(|e| e.contains("not found") && e.contains("Baaz's")), "{verdict}");
        let wake = wake_text(&[judged]);
        assert!(wake.contains("not checked: Baaz could not run"), "{wake}");
        // A real failing test is still the worker's to fix.
        let mut task = queued_writer();
        task.id = "task-failing00".into();
        let (other, _) = cut_writer_worktree(&mut task, &state, &root, None, "baaz/").expect("cut");
        worked(&mut task, &other.path);
        task.fixups = 0;
        task.check = Some("echo 'FAIL adds'; exit 1".into());
        let (judged, fixup) = judge_found(task, Some(&root));
        assert!(fixup.is_some_and(|text| text.contains("Fix it")), "a failing test goes back to the worker");
        assert_eq!(judged.status, Status::Running);
        baaz_core::db::close(baaz_core::db::path_in(&state));
        for wt in [&worktree.path, &other.path] {
            let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", &wt.to_string_lossy()]).output();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 5.10: launch sweeps the task worktrees earlier runs
    /// left locked — one whose task is gone (removed, or archived with its
    /// commits: branch kept), one whose task stopped with nothing committed
    /// — and leaves a running task's alone; `git worktree list` shows only
    /// main and the running one afterwards.
    #[test]
    fn launch_sweeps_task_worktrees_left_behind() {
        let (dir, root, state) = lead_with_dependencies("sweep");
        let listed = || git(&root, &["worktree", "list", "--porcelain"]).lines().filter(|l| l.starts_with("worktree ")).count();
        let cut = |id: &str| {
            let mut task = Task { id: id.into(), ..queued_writer() };
            let (made, _) = cut_writer_worktree(&mut task, &state, &root, None, "baaz/").expect("cut");
            (task, made)
        };
        let (_, orphan) = cut("task-orphan000");
        let (_, orphan_work) = cut("task-orphanwk0");
        worked(&mut queued_writer(), &orphan_work.path);
        let (mut stopped, stopped_tree) = cut("task-stopped00");
        stopped.status = Status::Stopped;
        let (mut running, running_tree) = cut("task-running00");
        running.status = Status::Running;
        assert_eq!(listed(), 5);
        let locked = |path: &Path| git(&root, &["worktree", "list", "--porcelain"]).split("\n\n").any(|b| b.contains(&format!("worktree {}", path.display())) && b.contains("locked"));
        assert!(locked(&orphan.path) && locked(&stopped_tree.path), "left locked");

        let gone = sweep_task_worktrees(&state, &[stopped, running], &Default::default());
        assert_eq!(gone, 3, "the two orphans and the stopped task's");
        for path in [&orphan, &orphan_work, &stopped_tree] {
            assert!(!path.path.exists(), "{} swept", path.path.display());
        }
        assert!(running_tree.path.exists(), "a running task's worktree stays");
        assert_eq!(listed(), 2, "main and the running task's");
        assert!(!git(&root, &["branch", "--list", &orphan_work.branch]).is_empty(), "an orphan's commits stay on its branch");
        baaz_core::db::close(baaz_core::db::path_in(&state));
        let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", &running_tree.path.to_string_lossy()]).output();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn queued_writer() -> Task {
        Task {
            id: "task-0123456789".into(),
            lead_session: "lead".into(),
            lead_provider: "claude-code".into(),
            worker_session: None,
            provider: "codex".into(),
            model: None,
            parent: None,
            depth: 1,
            role: Role::Writer,
            worktree: None,
            status: Status::Queued,
            title: "Build packs".into(),
            prompt: String::new(),
            inputs: Vec::new(),
            criteria: Vec::new(),
            check: None,
            scope: Vec::new(),
            verdict: None,
            report: None,
            budget: Budget::default(),
            used_tokens: 0,
            generation: 0,
            after: Vec::new(),
            watched: false,
            past_workers: Vec::new(),
            base: None,
            fixups: 0,
            stall: None,
            prodded: None,
            setup_problem: None,
            effort: None,
            created_at: 0,
            updated_at: 0,
            started_at: None,
        }
    }
}

#[cfg(test)]
mod judge_scope_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").current_dir(dir).args(args).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn commit(dir: &Path, message: &str) {
        git(dir, &["add", "-A"]);
        git(dir, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", message]);
    }

    /// A lead repository with `src/app.js` committed, and a worker worktree
    /// cut at `base`.
    fn lead(tag: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("baaz-judge-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lead/src")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let root = dir.join("lead");
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("src/app.js"), "one\n").unwrap();
        commit(&root, "first");
        (dir, root)
    }

    fn worker(dir: &Path, root: &Path, base: &str) -> PathBuf {
        let wt = dir.join("wt");
        git(root, &["worktree", "add", "-q", "-b", "baaz/task-t", &wt.to_string_lossy(), base]);
        wt
    }

    fn task(wt: &Path, base: &str) -> Task {
        Task {
            id: "task-t".into(),
            lead_session: "lead".into(),
            lead_provider: "claude-code".into(),
            worker_session: Some("w".into()),
            provider: "codex".into(),
            model: None,
            parent: None,
            depth: 1,
            role: Role::Writer,
            worktree: Some(wt.to_string_lossy().into_owned()),
            status: Status::Reported,
            title: "Build packs".into(),
            prompt: String::new(),
            inputs: Vec::new(),
            criteria: Vec::new(),
            check: Some("true".into()),
            scope: vec!["src/".into()],
            verdict: None,
            report: Some(json!({"result": "done"})),
            budget: Budget::default(),
            used_tokens: 0,
            generation: 0,
            after: Vec::new(),
            watched: false,
            past_workers: Vec::new(),
            base: Some(base.to_owned()),
            fixups: 1,
            stall: None,
            prodded: None,
            setup_problem: None,
            effort: None,
            created_at: 0,
            updated_at: 0,
            started_at: Some(0),
        }
    }

    fn failures(task: &Task) -> Vec<String> {
        serde_json::from_value(task.verdict.as_ref().unwrap()["failures"].clone()).unwrap()
    }

    /// Plan 100 §8: a check that fails in a worktree whose setup did not
    /// run is the environment's: no fix-up turn for the worker, the person
    /// (or the lead) hears why. One that passes there still passes, and a
    /// failure where setup ran is still the worker's.
    #[test]
    fn a_failure_where_setup_did_not_run_is_never_the_workers() {
        let (dir, root) = lead("setup");
        let head = git(&root, &["rev-parse", "HEAD"]);
        let wt = worker(&dir, &root, &head);
        std::fs::write(wt.join("src/app.js"), "two\n").unwrap();
        commit(&wt, "work");
        let failing = |problem: Option<&str>| {
            let mut task = task(&wt, &head);
            task.check = Some("echo 'Vite manifest not found'; exit 1".into());
            task.fixups = 0;
            task.setup_problem = problem.map(str::to_owned);
            task
        };
        let (judged, fixup) = judge_found(failing(None), Some(&root));
        assert!(fixup.is_some() && judged.status == Status::Running, "setup ran: the failure goes back to the worker: {:?}", judged.verdict);
        let (judged, fixup) = judge_found(failing(Some("exit 1")), Some(&root));
        assert_eq!((fixup, judged.status), (None, Status::NeedsYou), "{:?}", judged.verdict);
        let verdict = judged.verdict.unwrap();
        assert!(verdict["environment"].as_str().is_some_and(|why| why.contains("setup did not run in this worktree (exit 1)")), "{verdict}");
        assert!(failures(&judged_with(verdict)).is_empty(), "nothing is the worker's");
        let mut passing = failing(Some("exit 1"));
        passing.check = Some("true".into());
        let (judged, _) = judge_found(passing, Some(&root));
        assert_eq!(judged.status, Status::Passed, "{:?}", judged.verdict);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn judged_with(verdict: Value) -> Task {
        let mut task = task(Path::new("/nowhere"), "HEAD");
        task.verdict = Some(verdict);
        task
    }

    /// docs/90 5.2: the done-check judges only what the worker
    /// changed. A carried baseline (in the snapshot it started from, or
    /// committed by the worker itself while the lead still holds it
    /// uncommitted) passes; a real out-of-scope edit fails, named; a
    /// baseline the lead committed after the cut passes, whether the worker
    /// took the lead's branch in or not.
    #[test]
    fn the_done_check_judges_only_what_the_worker_changed() {
        // Carried in the snapshot (5.1): the plan is in the base.
        let (dir, root) = lead("snapshot");
        std::fs::write(root.join("plan.md"), "the plan\n").unwrap();
        let snap = baaz_core::worktrees::lead_state(&root).unwrap().commit;
        let wt = worker(&dir, &root, &snap);
        std::fs::write(wt.join("src/app.js"), "two\n").unwrap();
        commit(&wt, "work");
        let (judged, _) = judge_found(task(&wt, &snap), Some(&root));
        assert_eq!(judged.status, Status::Passed, "{:?}", judged.verdict);
        // An out-of-scope edit fails, named.
        std::fs::write(wt.join("README.md"), "mine\n").unwrap();
        commit(&wt, "out of scope");
        let (judged, _) = judge_found(task(&wt, &snap), Some(&root));
        assert_eq!(judged.status, Status::NeedsYou);
        assert_eq!(failures(&judged), vec!["files outside the task's scope changed: README.md".to_owned()]);
        let _ = std::fs::remove_dir_all(&dir);

        // Cut at HEAD (before 5.1): the worker commits the lead's
        // uncommitted baseline itself; it equals the lead's file, so it
        // never counts.
        let (dir, root) = lead("carried");
        let head = git(&root, &["rev-parse", "HEAD"]);
        let wt = worker(&dir, &root, &head);
        std::fs::write(root.join("plan.md"), "the plan\n").unwrap();
        std::fs::write(wt.join("plan.md"), "the plan\n").unwrap();
        std::fs::write(wt.join("src/app.js"), "two\n").unwrap();
        commit(&wt, "baseline and work");
        let (judged, _) = judge_found(task(&wt, &head), Some(&root));
        assert_eq!(judged.status, Status::Passed, "{:?}", judged.verdict);

        // The lead commits the same baseline after the cut: still a pass,
        // and also once the worker merges the lead's branch in.
        git(&root, &["add", "plan.md"]);
        std::fs::write(root.join("notes.md"), "lead's own\n").unwrap();
        commit(&root, "lead commits the baseline");
        let (judged, _) = judge_found(task(&wt, &head), Some(&root));
        assert_eq!(judged.status, Status::Passed, "{:?}", judged.verdict);
        git(&wt, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "merge", "-q", "--no-edit", "main"]);
        let (judged, _) = judge_found(task(&wt, &head), Some(&root));
        assert_eq!(judged.status, Status::Passed, "the lead's own notes.md came with the merge: {:?}", judged.verdict);
        // The lead moves on again: what came in with the merge is measured
        // from the merge-base, so it still never counts.
        std::fs::write(root.join("notes.md"), "lead's own, later\n").unwrap();
        commit(&root, "lead moves on");
        let (judged, _) = judge_found(task(&wt, &head), Some(&root));
        assert_eq!(judged.status, Status::Passed, "{:?}", judged.verdict);
        // Without the lead's folder the old measure stands: it fails.
        let (judged, _) = judge_found(task(&wt, &head), None);
        assert_eq!(judged.status, Status::NeedsYou);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
