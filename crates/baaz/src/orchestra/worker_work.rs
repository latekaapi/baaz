//! Blocking worktree, verdict and landing operations for worker tasks.

use std::collections::HashMap;

use baaz_core::tasks::{self as core, Code, Refusal, Status, Task};
use mcp_bridge::names;
use serde_json::{json, Value};

use super::{all_tasks, now, with_db};

/// How long one git read about a task's work may take. Longer than the
/// header's: a read that is given up on is never taken as "no commit".
const JUDGE_READ: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 2 } else { 20 });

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
/// carried, what was left out and what was cloned (or linked). A task that
/// goes on from other work (`continues`) is cut from that work's tip
/// instead, and lands it with its own ([`continued`]); once that work has
/// landed, from the lead's folder as any other. Blocking.
pub(crate) fn cut_writer_worktree(task: &mut Task, state_dir: &std::path::Path, root: &std::path::Path, project: Option<&str>, prefix: &str) -> Result<(baaz_core::worktrees::Worktree, Value), String> {
    if let Some(from) = task.continues.clone() {
        let id = from.clone();
        match with_db(move |conn| crate::db::tasks::load(conn, &id).ok().flatten()).flatten().filter(|task| task.status == Status::Landed) {
            None => return cut_from_earlier(task, &from, state_dir, root, project, prefix),
            // It landed while this one waited: its branch may be gone, and
            // its work is in the folder this one is cut from.
            Some(landed) => {
                task.continues = None;
                task.inputs.push(format!("The work of \"{}\", which you go on from, is in your branch already: read it with git log, and do not redo it.", landed.title));
            }
        }
    }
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
    let mut carried = json!({
        "branch": worktree.branch,
        "from": lead.head,
        "carried": lead.carried,
        "skipped": skipped_summary(&lead.skipped),
        "note": if lead.carried.is_empty() { "cut from this folder's HEAD; there was no uncommitted work to carry" } else { "cut from this folder's HEAD plus its uncommitted work (carried); the worker is judged and landed only on what it changes after that" },
    });
    lend(root, &worktree, &mut carried);
    tell_missing(task, root, &worktree.path, &lead.skipped, &mut carried);
    Ok((worktree, carried))
}

/// What a worktree was cut without, by why: how many, and the folders that
/// hold most of them ("shots/ (49)").
fn skipped_summary(skipped: &[(String, String)]) -> Value {
    const NAMED: usize = 12;
    let mut by_reason: std::collections::BTreeMap<&str, std::collections::BTreeMap<&str, Vec<&str>>> = std::collections::BTreeMap::new();
    for (path, why) in skipped {
        let folder = path.trim_end_matches('/').rfind('/').map_or("", |at| &path[..=at]);
        by_reason.entry(why).or_default().entry(folder).or_default().push(path);
    }
    let summary = by_reason.into_iter().map(|(why, folders)| {
        let count: usize = folders.values().map(Vec::len).sum();
        let mut named: Vec<(usize, String)> = Vec::new();
        for (folder, paths) in folders {
            // The top folder's are named one by one: they have no other name.
            if folder.is_empty() || paths.len() == 1 {
                named.extend(paths.into_iter().map(|path| (1, path.to_owned())));
            } else {
                named.push((paths.len(), format!("{folder} ({})", paths.len())));
            }
        }
        named.sort_by_key(|(held, _)| std::cmp::Reverse(*held));
        let left: usize = named.iter().skip(NAMED).map(|(held, _)| held).sum();
        let mut entry = json!({"count": count, "such_as": named.into_iter().take(NAMED).map(|(_, name)| name).collect::<Vec<_>>()});
        if left > 0 {
            entry["others"] = json!(left);
        }
        (why.to_owned(), entry)
    });
    Value::Object(summary.collect())
}

/// How the brief's line for a file its worktree was cut without begins, and
/// what follows the file's path in it.
const NOT_THERE: &str = "Not in your worktree: ";
const WHY_NOT: &str = " \u{b7} ";

/// The file such a line is about.
pub(super) fn not_there(input: &str) -> Option<&str> {
    input.strip_prefix(NOT_THERE)?.split(WHY_NOT).next()
}

/// The lines about files that came after the worktree was cut (its setup put
/// them there) go. Blocking.
pub(super) fn drop_found(inputs: &mut Vec<String>, worktree: &std::path::Path) {
    inputs.retain(|input| not_there(input).is_none_or(|path| worktree.join(path).symlink_metadata().is_err()));
}

/// Plan 101 F11: the worker's brief says where each named file its worktree
/// lacks is, and `carried` says which to the lead. Blocking.
fn tell_missing(task: &mut Task, root: &std::path::Path, worktree: &std::path::Path, skipped: &[(String, String)], carried: &mut Value) {
    let missing = named_but_missing(task, root, worktree, skipped);
    if missing.is_empty() {
        return;
    }
    let ignored = |why: &str| why == "ignored";
    for Missing { path, why, more, .. } in &missing {
        let why = if ignored(why) { "git leaves it out".to_owned() } else { format!("it is {why}, untracked") };
        let why = if *more > 0 { format!("{why}, and {more} more in its folder") } else { why };
        task.inputs.push(format!("{NOT_THERE}{path}{WHY_NOT}{why}. Read it in {} and change nothing there.", root.display()));
    }
    let mut note = "the worker is told where to read them, but for those the project's setup puts there".to_owned();
    if missing.iter().any(|one| ignored(&one.why)) {
        note.push_str(&format!("; for every worktree to have the ignored ones, name them in copy or link in {}", baaz_core::worktrees::PROJECT_FILE));
    }
    carried["not_in_the_worktree"] = json!({
        "files": missing.iter().map(|one| {
            let mut row = json!({"path": one.path, "why": one.why, "named_in": one.named_in});
            if one.more > 0 {
                row["and_more_there"] = json!(one.more);
            }
            row
        }).collect::<Vec<_>>(),
        "note": note,
    });
}

/// A file or folder a worker is pointed at that its worktree lacks.
struct Missing {
    path: String,
    why: String,
    named_in: String,
    /// How many more were left out of the same folder, when the folder is
    /// what is named.
    more: usize,
}

/// The paths left out of `worktree` that the brief, the files a project's
/// agents read, or a document one of those points at names: each with why it
/// was left out, and where it is named, those the brief names first when
/// there are many. Of a folder that is there without some of its files, the
/// first of them. Installed dependencies and build
/// output are the worktree's own to make. Blocking.
fn named_but_missing(task: &Task, root: &std::path::Path, worktree: &std::path::Path, skipped: &[(String, String)]) -> Vec<Missing> {
    const MADE_THERE: [&str; 8] = ["target", "dist", "build", "out", ".next", ".nuxt", ".svelte-kit", "coverage"];
    const DOCS: usize = 24;
    const DOC_MOST: u64 = 512 * 1024;
    let brief = std::iter::once(&task.prompt).chain(&task.inputs).chain(task.criteria.iter().map(|c| &c.text)).cloned().collect::<Vec<_>>().join("\n");
    let mut names: Vec<(String, String)> = named_paths(&brief, "").into_iter().map(|path| (path, "the task".to_owned())).collect();
    // The documents to read, and how far from the brief each is.
    let documents = |names: &[String]| names.iter().filter(|path| path.ends_with(".md")).cloned().collect::<Vec<_>>();
    let mut docs: Vec<(String, u8)> = ["AGENTS.md", "CLAUDE.md", "README.md"].map(|name| (name.to_owned(), 0)).to_vec();
    docs.extend(documents(&names.iter().map(|(path, _)| path.clone()).collect::<Vec<_>>()).into_iter().map(|path| (path, 1)));
    let mut at = 0;
    while let Some((doc, depth)) = docs.get(at).cloned().filter(|_| at < DOCS) {
        at += 1;
        let file = root.join(&doc);
        let Some(text) = file.metadata().ok().filter(|meta| meta.is_file() && meta.len() <= DOC_MOST).and_then(|_| std::fs::read_to_string(&file).ok()) else { continue };
        let folder = doc.rsplit_once('/').map_or("", |(folder, _)| folder);
        let found = named_paths(&text, folder);
        if depth < 2 {
            for path in documents(&found) {
                if docs.iter().all(|(known, _)| known != &path) {
                    docs.push((path, depth + 1));
                }
            }
        }
        names.extend(found.into_iter().map(|path| (path, doc.clone())));
    }
    let left: HashMap<&str, &str> = skipped.iter().map(|(path, why)| (path.trim_end_matches('/'), why.as_str())).collect();
    let made = |path: &str| path.split('/').any(|part| baaz_core::worktrees::DEPENDENCY_FOLDERS.contains(&part)) || MADE_THERE.contains(&path.rsplit('/').next().unwrap_or(path));
    let lacks = |path: &str| worktree.join(path).symlink_metadata().is_err();
    let mut out: Vec<Missing> = Vec::new();
    for (name, named_in) in names {
        // The path itself, or the ignored folder it is in: all of that, or
        // when some of it was copied, the file that was not.
        let up = std::iter::successors(Some(name.as_str()), |path| path.rsplit_once('/').map(|(folder, _)| folder));
        let found = match up.filter_map(|path| left.get_key_value(path)).next() {
            Some((path, why)) if lacks(path) => Some((*path, *why, 0)),
            Some((_, why)) if root.join(&name).symlink_metadata().is_ok() && lacks(&name) => Some((name.as_str(), *why, 0)),
            Some(_) => None,
            // A folder that is there, some of its files left out.
            None => {
                let within = format!("{name}/");
                let mut inside: Vec<(&str, &str)> = left.iter().map(|(path, why)| (*path, *why)).filter(|(path, _)| path.starts_with(&within) && !path[within.len()..].starts_with('.') && !made(path) && lacks(path)).collect();
                inside.sort_unstable();
                inside.first().map(|(path, why)| (*path, *why, inside.len() - 1))
            }
        };
        let Some((path, why, more)) = found.filter(|(path, ..)| !made(path) && out.iter().all(|known| known.path != *path)) else { continue };
        out.push(Missing { path: path.to_owned(), why: why.to_owned(), named_in, more });
        if out.len() == 20 {
            break;
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// The paths `text` names, from the project's root: each as written, and as
/// a document in `folder` would mean it. A bare word is one only in
/// backticks or with a dot in it: "show the data" names no folder.
fn named_paths(text: &str, folder: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (i, stretch) in text.split('`').enumerate() {
        let words = stretch.split(|c: char| c.is_whitespace() || "()[]<>{}\"',;:|*".contains(c));
        for word in words {
            let word = word.split('#').next().unwrap_or_default().trim_end_matches(['.', '!', '?']);
            if word.is_empty() || !(i % 2 == 1 || word.contains(['/', '.'])) {
                continue;
            }
            for from in ["", folder] {
                if let Some(path) = joined(from, word).filter(|path| !out.contains(path)) {
                    out.push(path);
                }
            }
        }
    }
    out
}

/// `word` from `folder`, with its `.` and `..` worked out; `None` when it is
/// nothing inside the project.
fn joined(folder: &str, word: &str) -> Option<String> {
    let mut parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    for part in word.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()?),
            part => parts.push(part),
        }
    }
    Some(parts.join("/")).filter(|path| !path.is_empty())
}

/// docs/90 5.10, 5.11: the worker (and Baaz's check) find the lead's
/// installed dependencies in `worktree`, never a missing tool, as a clone of
/// its own that it may write into; `carried` says so.
fn lend(root: &std::path::Path, worktree: &baaz_core::worktrees::Worktree, carried: &mut Value) {
    let lent = baaz_core::worktrees::lend_dependencies(root, &worktree.path);
    if !lent.cloned.is_empty() {
        carried["dependencies"] = json!({"cloned_from_this_folder": lent.cloned, "note": "the installed dependencies are a copy of this folder's, the worker's own to write into; do not install them again"});
    }
    if !lent.linked.is_empty() {
        carried["dependencies"]["linked_from_this_folder"] = json!(lent.linked);
        carried["dependencies"]["linked_note"] = json!("these could not be copied here, so they are links to this folder's: a write there changes this folder's");
    }
}

/// The work a task goes on from (`delegate`'s `base`).
struct Continued {
    /// Where that work stands.
    tip: String,
    /// Where it began: a land brings in everything after it.
    base: String,
    /// What the new worker is told of it.
    input: String,
}

/// The task `from` means: its id, or the branch its worktree is on, so a
/// worker's branch named as `base` is that task's work, not a branch of the
/// person's. Anything else is `from` itself. Blocking.
pub(super) fn task_named(from: String) -> String {
    let all = with_db(|conn| crate::db::tasks::load_all(conn).unwrap_or_default()).unwrap_or_default();
    if all.iter().any(|task| task.id == from) {
        return from;
    }
    let state_dir = crate::store::support_dir();
    let on = |task: &&Task| task.worktree.as_deref().and_then(|folder| baaz_core::worktrees::by_path(&state_dir, std::path::Path::new(folder))).is_some_and(|worktree| worktree.branch == from);
    all.iter().filter(|task| task.status != Status::Landed).find(on).map(|task| task.id.clone()).unwrap_or(from)
}

/// The tasks `task` went on from, nearest first. Blocking.
fn earlier_work(task: &Task) -> Vec<Task> {
    let mut out: Vec<Task> = Vec::new();
    let mut next = task.continues.clone();
    while let Some(id) = next.take().filter(|id| out.iter().all(|t| &t.id != id)) {
        let Some(from) = with_db(move |conn| crate::db::tasks::load(conn, &id).ok().flatten()).flatten() else { break };
        next = from.continues.clone();
        out.push(from);
    }
    out
}

/// Where a land of `task` starts: at the beginning of the `earlier` work it
/// brings in, or, once some of that is in the lead's branch (`landed`), at
/// where the work after it was cut.
fn land_base(task: &Task, earlier: &[Task], landed: impl Fn(&Task) -> bool) -> Option<String> {
    let mut step = task;
    for from in earlier {
        if landed(from) {
            return step.own_base().map(str::to_owned);
        }
        step = from;
    }
    task.base.clone()
}

/// What nobody passed of the other work a land of `task` brings in, a line
/// each under that work's title: what it went on from, up to what `is_in` the
/// project already, and what its worker merged. Not what an accept of later
/// work passed with it ([`core::passed_before`]). Blocking.
pub(super) fn open_before(task: &Task, all: &[Task], is_in: impl Fn(&Task) -> bool) -> Vec<String> {
    let (mut open, mut passed) = (Vec::new(), core::passed_before(task, all));
    for from in earlier_work(task).iter().take_while(|from| !is_in(from)) {
        open.extend(open_in(from, all).into_iter().filter(|line| !passed.iter().any(|told| super::landing::same_line(told, line))));
        passed.extend(core::passed_before(from, all));
    }
    let merged = merged_in(task, all).unwrap_or_else(|why| {
        open.push(format!("- {}: what its worker merged (not proven: {why})", task.title));
        Vec::new()
    });
    for merged in merged.into_iter().filter(|merged| merged.held && !is_in(merged.from)) {
        let from = merged.from;
        let mut lines = open_in(from, all);
        // Its lead did not set `task` on top of it, as it did with the rest.
        if lines.is_empty() && from.status.settled() && !from.judged().is_some_and(|judged| judged["passed"] == true) {
            lines.push(format!("- {}: its work (not passed: it is {})", from.title, from.status.as_str()));
        }
        open.extend(lines.into_iter().filter(|line| !passed.iter().any(|told| super::landing::same_line(told, line))).filter(|line| !open.contains(line)).collect::<Vec<_>>());
    }
    open
}

/// What is open in `from`, work another task brings in: of work that passed
/// what nobody passed ([`core::unreviewed`]); of any other what a review
/// holds against it, and that it still runs or waits for an answer. That it
/// did not pass its check is in the later task's verdict, whose own check ran
/// over it.
fn open_in(from: &Task, all: &[Task]) -> Vec<String> {
    let line = |open: core::Open| format!("- {}: {open}", from.title);
    if from.judged().is_some_and(|judged| judged["passed"] == true) {
        return core::unreviewed(from, all).into_iter().map(line).collect();
    }
    let going = if from.question.is_some() { Some("waiting for an answer") } else { (!from.status.settled()).then_some(from.status.as_str()) };
    let runs = going.map(|how| core::Open { what: "its work".into(), state: "not over".into(), by: format!("it is {how}") });
    core::held_against(from, all).into_iter().chain(runs).map(line).collect()
}

/// Whether `task`'s work is in `root`'s branch, landed or merged by hand.
/// Blocking.
pub(super) fn is_in(state_dir: &std::path::Path, root: &std::path::Path, task: &Task) -> bool {
    task.status == Status::Landed || matches!(merged_already(state_dir, root, task), Ok(baaz_core::land::Merged::Yes))
}

/// The lead's other work a land of `task` brings in with it, not landed
/// itself: what it went on from, and what its worker merged. Blocking.
fn brought_in(task: &Task, all: &[Task]) -> Vec<Task> {
    let mut out: Vec<Task> = earlier_work(task).into_iter().take_while(|from| from.status != Status::Landed).collect();
    for merged in merged_in(task, all).unwrap_or_default() {
        if merged.held && merged.from.status != Status::Landed && out.iter().all(|known| known.id != merged.from.id) {
            out.push(merged.from.clone());
        }
    }
    out
}

/// Another writer's work in a branch: `at` is the last commit of it there.
/// `held`: the branch's history has it; else its content may be there.
struct Merged<'a> {
    from: &'a Task,
    at: String,
    held: bool,
}

/// The work of the same lead's other writers that `task`'s worker merged
/// into its branch, whether or not it was told to wait for them; of those it
/// comes `after`, also what it took in as commits of its own (a squash or a
/// rebase). Blocking.
///
/// A commit two branches share says nothing of whose it is: both may have
/// merged a third, or one merged the other. It is `from`'s when `from`'s
/// worker made it ([`made_in`]); where nothing says who did, when it is on
/// `from`'s own line of commits and not on `task`'s.
fn merged_in<'a>(task: &Task, all: &'a [Task]) -> Result<Vec<Merged<'a>>, String> {
    let git = |args: &[&str]| task_git(task, args);
    let lines = |out: Option<String>| out.unwrap_or_default().lines().map(str::to_owned).collect::<Vec<_>>();
    let line_of = |of: &str, base: &str| Ok::<_, String>(lines(git(&["rev-list", "--first-parent", &format!("{base}..{of}")])?));
    let begun = own_base(task);
    // Newest first; without what it was cut from, no merge of its worker's.
    let here = lines(git(&["rev-list", "--topo-order", &format!("{begun}..HEAD")])?);
    let (own, own_line) = (made_in(task, &begun), line_of("HEAD", &begun)?);
    let mut out = Vec::new();
    for from in all.iter().filter(|from| from.role.writes() && from.id != task.id && from.lead_session == task.lead_session) {
        let Some(base) = from.own_base() else { continue };
        let tip = tip_of(from).or_else(|| from.judged().and_then(|verdict| verdict["tip"].as_str()).map(str::to_owned));
        let Some(tip) = tip.filter(|tip| tip != base) else { continue };
        let made = made_in(from, base);
        let line = if made.whole { Vec::new() } else { line_of(&tip, base)? };
        let theirs = |commit: &&String| made.commits.contains(*commit) || (line.contains(*commit) && !own.commits.contains(*commit) && (own.whole || !own_line.contains(*commit)));
        if let Some(at) = here.iter().find(theirs) {
            out.push(Merged { from, at: at.clone(), held: true });
        } else if task.after.contains(&from.id) {
            out.push(Merged { from, at: tip, held: false });
        }
    }
    Ok(out)
}

/// The commits made in a task's worktree.
#[derive(Default)]
struct Made {
    commits: Vec<String>,
    /// These are all of them. Not once the worktree is gone, or was made
    /// anew for work already done, as when a worker is unarchived.
    whole: bool,
}

/// What was made in `task`'s worktree, cut at `base`, as that folder's own
/// log of where it stood says: a commit it only moved to (a fast-forward, a
/// checkout) was not. Blocking.
fn made_in(task: &Task, base: &str) -> Made {
    let Some(log) = task_git(task, &["log", "--walk-reflogs", "--format=%H %gs", "HEAD"]).ok().flatten() else { return Made::default() };
    let entries: Vec<(&str, &str)> = log.lines().map(|line| line.split_once(' ').unwrap_or((line, ""))).collect();
    let whole = entries.last().is_some_and(|(first, _)| task_git(task, &["merge-base", "--is-ancestor", first, base]).is_ok_and(|yes| yes.is_some()));
    Made { commits: entries.into_iter().filter(|(_, how)| makes_commit(how)).map(|(at, _)| at.to_owned()).collect(), whole }
}

/// Whether a line of a worktree's log is of a commit made there: `how` is
/// git's word for the step, `commit (amend): …` or `pull --rebase (pick): …`.
fn makes_commit(how: &str) -> bool {
    let (step, rest) = how.split_once(": ").unwrap_or((how, ""));
    if step.starts_with("commit") {
        return true;
    }
    let made = ["merge", "pull", "rebase", "cherry-pick", "revert", "am"].iter().any(|kind| step.split(' ').next() == Some(*kind));
    made && !rest.eq_ignore_ascii_case("fast-forward") && !["(start)", "(finish)", "(abort)"].iter().any(|end| step.ends_with(end))
}

/// The earlier work a land of `task` would bring in that did not pass, in
/// words: the task itself is judged on what it adds. Blocking.
fn brings_unproven(task: &Task, all: &[Task]) -> Vec<String> {
    let brought = brought_in(task, all);
    brought
        .iter()
        .filter_map(|from| {
            if !from.status.settled() {
                return Some(format!("“{}”, which is not finished", from.title));
            }
            // One stopped with `task_stop` was never judged.
            let Some(judged) = from.judged().filter(|judged| judged.get("commits").is_some()) else {
                return (commits_of(from) != Ok(0)).then(|| format!("“{}”, which was stopped before Baaz checked it", from.title));
            };
            if judged["passed"] == true || judged["commits"] == 0 {
                return None;
            }
            let why: Vec<&str> = judged["failures"].as_array().into_iter().flatten().filter_map(Value::as_str).chain(judged["cause"].as_str()).collect();
            Some(if why.is_empty() { format!("“{}”, which did not pass", from.title) } else { format!("“{}”, which did not pass ({})", from.title, why.join("; ")) })
        })
        .collect()
}

/// Find the work `from` names: a task's id, or a branch of this
/// repository. A task's uncommitted files are saved to a ref first, and the
/// new worker is told where. Blocking.
fn continued(from: &str, state_dir: &std::path::Path, root: &std::path::Path) -> Result<Continued, String> {
    let id = from.to_owned();
    let earlier = with_db(move |conn| crate::db::tasks::load(conn, &id).ok().flatten()).flatten();
    let (branch, base) = match &earlier {
        Some(task) => (task_branch(state_dir, task).1, task.base.clone()),
        None => (from.to_owned(), None),
    };
    let tip = lead_git(root, &["rev-parse", "--verify", "--end-of-options", &format!("{branch}^{{commit}}")])?.ok_or_else(|| format!("there is no task or branch {from} here"))?;
    let base = match base {
        Some(base) => base,
        None => lead_git(root, &["merge-base", "HEAD", &tip])?.ok_or_else(|| format!("{from} shares no history with this folder"))?,
    };
    let mut input = match &earlier {
        Some(task) => format!("Your branch goes on from the work of \"{}\", which is committed on it already: read it with git log and git diff {base}..HEAD, and do not redo it.", task.title),
        None => format!("Your branch goes on from {from}: read it with git log and git diff {base}..HEAD, and do not redo it."),
    };
    if let Some(task) = &earlier {
        if let Some(kept) = preserve_uncommitted(state_dir, task)?.or_else(|| task.verdict.as_ref()?.get("preserved").cloned()) {
            let files: Vec<&str> = kept["files"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let reference = kept["ref"].as_str().unwrap_or_default();
            input.push_str(&format!(" It also left uncommitted files, saved in the git ref {reference} ({}): take what you need with git show {reference}:<path>.", files.join(", ")));
        }
    }
    Ok(Continued { tip, base, input })
}

/// [`cut_writer_worktree`] for a task that goes on from other work.
fn cut_from_earlier(task: &mut Task, from: &str, state_dir: &std::path::Path, root: &std::path::Path, project: Option<&str>, prefix: &str) -> Result<(baaz_core::worktrees::Worktree, Value), String> {
    let earlier = continued(from, state_dir, root)?;
    let short: String = task.id.trim_start_matches("task-").chars().take(8).collect();
    let worktree = baaz_core::worktrees::create(&baaz_core::worktrees::CreateSpec {
        state_dir,
        project_root: root,
        project_id: project,
        branch_prefix: prefix,
        name: Some(&format!("task-{short}")),
        base: Some(&earlier.tip),
    })?;
    task.worktree = Some(worktree.path.to_string_lossy().into_owned());
    task.base = Some(earlier.base);
    task.cut = Some(earlier.tip.clone());
    task.inputs.push(earlier.input);
    let mut carried = json!({
        "branch": worktree.branch,
        "from": earlier.tip,
        "continues": from,
        "note": format!("cut from the tip of {from}, not from this folder: your uncommitted work here is not in it. The worker is judged on what it adds; landing it brings in the earlier work with it"),
    });
    lend(root, &worktree, &mut carried);
    let left_out: Vec<(String, String)> = baaz_core::worktrees::ignored_in(root).into_iter().map(|path| (path, "ignored".to_owned())).collect();
    tell_missing(task, root, &worktree.path, &left_out, &mut carried);
    Ok((worktree, carried))
}

/// Save what `task`'s worktree holds uncommitted to a ref of its own,
/// touching neither its folder nor its branch: `{ref, files}`, `None` when
/// there is nothing to save. Blocking.
fn preserve_uncommitted(state_dir: &std::path::Path, task: &Task) -> Result<Option<Value>, String> {
    let (Some(worktree), _) = task_branch(state_dir, task) else { return Ok(None) };
    if !worktree.path.is_dir() {
        return Ok(None);
    }
    let files = baaz_core::land::dirty_paths(&worktree.path)?;
    if files.is_empty() {
        return Ok(None);
    }
    let saved = baaz_core::worktrees::one_at_a_time(|| baaz_core::worktrees::save(&worktree, &task.id))?;
    Ok(saved.map(|reference| json!({"ref": reference, "files": files})))
}

/// A task's worktree, when it is one of Baaz's, and the branch its work is
/// on (empty when neither the row nor the folder names one). Blocking.
fn task_branch(state_dir: &std::path::Path, task: &Task) -> (Option<baaz_core::worktrees::Worktree>, String) {
    let Some(folder) = task.worktree.as_deref().map(std::path::Path::new) else { return (None, String::new()) };
    let worktree = baaz_core::worktrees::by_path(state_dir, folder);
    let branch = worktree.as_ref().map(|w| w.branch.clone()).or_else(|| baaz_core::git_ops::read_tree(folder).map(|g| g.branch)).unwrap_or_default();
    (worktree, branch)
}

/// What a writer itself changed, for its scope: the
/// paths changed since its base (the lead's snapshot, 5.1) — or, when the
/// lead's branch has moved on and the worker took it in, since the
/// merge-base with it — less every path whose content in the worker's
/// `HEAD` equals the lead folder's (its `HEAD` or its file on disk) or what
/// other work it merged ([`merged_in`]) made of it: a baseline the worker carried, one the lead
/// committed after the cut, or the work it was told to build on never
/// counts. `lead` is the lead's folder; `None` skips all three. Blocking.
pub(crate) fn own_changes(task: &Task, base: &str, lead: Option<&std::path::Path>) -> Result<Vec<String>, String> {
    let git = |args: &[&str]| task_git(task, args);
    let lead_head = match lead {
        Some(lead) => lead_git(lead, &["rev-parse", "--verify", "HEAD^{commit}"])?,
        None => None,
    };
    let mut from = base.to_owned();
    if let Some(lead_head) = &lead_head {
        if let Some(meet) = git(&["merge-base", "HEAD", lead_head])? {
            // The lead moved on and the worker's branch holds that: measure
            // from where the two meet, never from behind it.
            if meet != from && git(&["merge-base", "--is-ancestor", &from, &meet])?.is_some() {
                from = meet;
            }
        }
    }
    let changed = changed_since(task, &from)?;
    let Some(lead) = lead else { return Ok(changed) };
    // Plan 101 F9: what came in with other writers' work, merged in, each
    // path as it was there.
    let all = if changed.is_empty() { Vec::new() } else { all_tasks() };
    let mut earlier: Vec<(String, Vec<String>)> = Vec::new();
    for merged in merged_in(task, &all)? {
        if let Some(begun) = git(&["merge-base", base, &merged.at])? {
            earlier.push((merged.at.clone(), changed_between(task, &begun, &merged.at)?));
        }
    }
    let mut own = Vec::new();
    for path in changed {
        let mine = git(&["rev-parse", "--verify", "--quiet", &format!("HEAD:{path}")])?;
        let in_lead_head = match &lead_head {
            Some(head) => lead_git(lead, &["rev-parse", "--verify", "--quiet", &format!("{head}:{path}")])?,
            None => None,
        };
        let on_disk = lead.join(&path);
        let in_lead_files = if on_disk.is_file() { lead_git(lead, &["hash-object", "--", &path])? } else { None };
        let same = match &mine {
            Some(blob) => in_lead_head.as_ref() == Some(blob) || in_lead_files.as_ref() == Some(blob),
            // Deleted by the worker: the lead has it nowhere either.
            None => in_lead_head.is_none() && !on_disk.exists(),
        };
        let mut from_earlier = false;
        for (tip, _) in earlier.iter().filter(|(_, paths)| paths.contains(&path)) {
            from_earlier |= git(&["rev-parse", "--verify", "--quiet", &format!("{tip}:{path}")])? == mine;
        }
        if !same && !from_earlier {
            own.push(path);
        }
    }
    Ok(own)
}

/// The paths `task`'s branch changed since `from`; a list of any size.
fn changed_since(task: &Task, from: &str) -> Result<Vec<String>, String> {
    changed_between(task, from, "HEAD")
}

/// The paths that differ between two commits, read in `task`'s worktree.
fn changed_between(task: &Task, from: &str, to: &str) -> Result<Vec<String>, String> {
    let folder = task.worktree.clone().unwrap_or_default();
    match baaz_core::git_ops::run_git_large(std::path::Path::new(&folder), &["diff", "--name-only", "--no-renames", "-z", &format!("{from}..{to}")], JUDGE_READ) {
        Ok(text) => Ok(text.split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect()),
        Err(why) if baaz_core::git_ops::unanswered(&why) => Err(unread("the worktree", &why)),
        Err(_) => Ok(Vec::new()),
    }
}

/// Why nothing is known: git never answered. Never read as "no commit".
fn unread(what: &str, why: &str) -> String {
    format!("Baaz could not read {what} ({why})")
}

/// `git <args>` in `dir` (`what`, in words): its trimmed output, `Ok(None)`
/// when git answered with a failure (no such commit), `Err` when it never
/// answered.
fn read_git(dir: &std::path::Path, what: &str, args: &[&str]) -> Result<Option<String>, String> {
    match baaz_core::git_ops::run_git(dir, args, JUDGE_READ) {
        Ok(text) => Ok(Some(text.trim().to_owned())),
        Err(why) if baaz_core::git_ops::unanswered(&why) => Err(unread(what, &why)),
        Err(_) => Ok(None),
    }
}

/// [`read_git`] in the lead's folder.
fn lead_git(lead: &std::path::Path, args: &[&str]) -> Result<Option<String>, String> {
    read_git(lead, "this folder", args)
}

/// The verdict on `task` (blocking): the task with its new status and
/// verdict, and — for the one automatic fix-up — the message to its worker.
/// Its scope is judged on what the worker itself changed ([`own_changes`];
/// `lead` is the lead's folder). `check` is what it runs, or why it may not
/// (the project check supplied by the caller).
pub(crate) fn judge(mut task: Task, lead: Option<&std::path::Path>, check: Result<baaz_core::checks::Check, String>) -> (Task, Option<String>) {
    let (at, reported) = (now(), task.updated_at);
    let _ = task.move_to(Status::Checking, at);
    if !task.role.writes() {
        // Plan 101 V1: finished, so what waits on it starts; what it found
        // is its outcome, which says "passed" of nothing.
        let review = task.review();
        task.verdict = Some(json!({"by": "the report", "criteria": core::review_lines(&task, review.as_ref())}));
        let _ = task.move_to(if task.report.is_some() { Status::Passed } else { Status::Failed }, at);
        return (task, None);
    }
    let Found { verdict, ok, failures, tail } = look_at(&task, lead, check);
    task.verdict = Some(verdict);
    if ok {
        let _ = task.move_to(Status::Passed, at);
        return (task, None);
    }
    // Only the worker's own failures go back to it; one that is only
    // Baaz's needs the person (or the lead) instead, and so does work that
    // is only outside its scope: the scope may be what is wrong.
    let scope_only = task.verdict.as_ref().is_some_and(|v| v.get("out_of_scope").is_some());
    if task.fixups == 0 && !failures.is_empty() && !scope_only {
        task.fixups = 1;
        task.prodded = None;
        // One bounded turn to fix it, also past its budget.
        task.grace = None;
        // The check, and the person's yes to it, were not its time.
        let back = now();
        task.uncharge(back - reported);
        let _ = task.move_to(Status::Running, back);
        let tail_block = if tail.is_empty() { String::new() } else { format!("\nThe end of the check's output:\n```\n{tail}\n```") };
        let message = baaz_core::origin::from_baaz(&format!("Baaz checked your work and it is not done yet:\n- {}{tail_block}\nFix it, commit, and call report again.", failures.join("\n- ")));
        return (task, Some(message));
    }
    let _ = task.move_to(Status::NeedsYou, at);
    (task, None)
}

/// What Baaz found when it looked at a writer's work.
struct Found {
    /// For the task: passed, commits, failures, per-criterion lines.
    verdict: Value,
    ok: bool,
    /// The worker's own failures, for a fix-up.
    failures: Vec<String>,
    /// The end of the check's output.
    tail: String,
}

/// Look at what a writer committed: how much, in scope or not, and whether
/// the check passes on it. Its report, when it made one, is matched to the
/// criteria; one it never made counts for nothing. Blocking.
fn look_at(task: &Task, lead: Option<&std::path::Path>, check: Result<baaz_core::checks::Check, String>) -> Found {
    let folder = task.worktree.clone().unwrap_or_default();
    let dir = std::path::Path::new(&folder);
    let base = own_base(task);
    let read = || -> Result<(u32, bool, Vec<String>, Vec<String>), String> {
        let commits = commits_of(task)?;
        let dirty = task_git(task, &["status", "--porcelain", "--untracked-files=normal"])?.is_some_and(|s| !s.is_empty());
        Ok((commits, dirty, changed_since(task, &base)?, own_changes(task, &base, lead)?))
    };
    let (commits, dirty, changed, own) = match read() {
        Ok(read) => read,
        // Nothing is known of its commits: Baaz's, and said as that.
        Err(cause) => {
            let lines: Vec<Value> = task.criteria.iter().map(|c| core::criterion_line(c, None, None)).collect();
            let environment = format!("{cause}, so it does not know what the worker committed. This is Baaz's, not the worker's work.");
            return Found { verdict: json!({"passed": false, "failures": [], "criteria": lines, "cause": cause, "environment": environment}), ok: false, failures: Vec::new(), tail: String::new() };
        }
    };
    let (check, not_agreed) = match check {
        Ok(check) => (check, None),
        Err(why) => (baaz_core::checks::detect(dir), Some(why)),
    };
    let out_of_scope: Vec<String> = own.iter().filter(|f| !task.in_scope(f)).cloned().collect();
    let check_files: Vec<String> = own.iter().filter(|f| touches_check(&check, f)).cloned().collect();
    let mut failures: Vec<String> = Vec::new();
    if commits == 0 {
        failures.push(if dirty { "the work is not committed".into() } else { "there is no commit".into() });
    }
    if !out_of_scope.is_empty() {
        failures.push(core::outside_words(&out_of_scope));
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
    // Plan 101 F9: only its scope is wrong, which its lead may widen.
    let scope_only = !out_of_scope.is_empty() && failures.len() == 1 && environment.is_none();
    // A check that could not run proves nothing either way.
    let command = check.describe();
    let lines: Vec<Value> = task.criteria.iter().zip(&matched).map(|(c, claim)| core::criterion_line(c, claim.as_ref(), environment.is_none().then_some((passed, command.as_str())))).collect();
    let mut verdict = json!({
        "passed": ok,
        "check": check.describe(),
        "commits": commits,
        "tip": tip_of(task),
        "failures": failures,
        "check_files_touched": check_files,
        "tail": if ok { Value::Null } else { json!(short_tail) },
        "criteria": lines,
    });
    let brings = if commits == 0 { Vec::new() } else { brings_unproven(task, &all_tasks()) };
    if !brings.is_empty() {
        verdict["brings_in"] = json!(brings);
    }
    if scope_only {
        verdict["out_of_scope"] = json!(out_of_scope);
    }
    // For a scope given while this ran; `keep_given` drops it from work
    // that passed.
    if scope_only || ok {
        verdict["own_files"] = json!(own);
    }
    if let Some(cause) = &environment {
        verdict["cause"] = json!(cause);
        verdict["environment"] = json!(format!("Baaz could not run {} where the worker's change is: {cause}. This is Baaz's, not the worker's work.", check.describe()));
    }
    Found { verdict, ok, failures, tail: short_tail }
}

/// Plan 101 F8: a writer stopped before it reported (its budget, its time,
/// gone quiet, its turns failing). What it committed is judged as a report's
/// would be and kept beside the reason (`verdict.judged`), so the person can
/// still take it; what it left uncommitted goes to a ref the verdict names,
/// never onto its branch. Blocking.
pub(crate) fn judge_stop(task: &Task, lead: Option<&std::path::Path>) -> Value {
    let mut verdict = task.verdict.clone().unwrap_or_else(|| json!({}));
    match preserve_uncommitted(&crate::store::support_dir(), task) {
        Ok(Some(kept)) => verdict["preserved"] = kept,
        Ok(None) => {}
        Err(why) => {
            crate::baaz_log!("orchestra: {}: its uncommitted files were not saved ({why}); they stay in its worktree", task.id);
            verdict["preserve_failed"] = json!(format!("its uncommitted files could not be saved ({why}); they are still in its worktree"));
        }
    }
    let dir = std::path::PathBuf::from(task.worktree.clone().unwrap_or_default());
    // No card goes up for work nobody reported: a check the person has not
    // agreed to is the cause it was not run.
    let check = match (&task.check, commits_of(task)) {
        (Some(command), _) => Ok(baaz_core::checks::Check::Command(command.clone())),
        (None, Ok(0)) => Ok(baaz_core::checks::Check::Parse),
        (None, _) => crate::agent_checks::project_check_agreed(&dir),
    };
    verdict["judged"] = look_at(task, lead, check).verdict;
    if !task.walk.is_empty() && verdict["judged"]["commits"] != 0 {
        use baaz_core::walks::{verdict as seen, Manifest};
        verdict["judged"]["screens"] = seen(&Manifest::none(&task.walk, None, now(), "Baaz stopped it before it reported; screens_walk captures them"), None);
    }
    verdict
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

/// [`read_git`] in `task`'s worktree. Blocking.
fn task_git(task: &Task, args: &[&str]) -> Result<Option<String>, String> {
    // It worked in the project folder: no branch of its own to read.
    let Some(folder) = task.worktree.as_deref() else { return Ok(None) };
    read_git(std::path::Path::new(folder), "the worktree", args)
}

/// Where a writer's own work counts from ([`Task::own_base`]).
fn own_base(task: &Task) -> String {
    task.own_base().unwrap_or("HEAD~1").to_owned()
}

/// The commit a task's branch stands at. Blocking.
pub(super) fn tip_of(task: &Task) -> Option<String> {
    task_git(task, &["rev-parse", "HEAD"]).ok().flatten().filter(|tip| !tip.is_empty())
}

/// The commits a writer made since its worktree was cut; `Err` when git
/// did not answer. Blocking.
pub(super) fn commits_of(task: &Task) -> Result<u32, String> {
    let counted = task_git(task, &["rev-list", "--count", &format!("{}..HEAD", own_base(task))])?;
    Ok(counted.and_then(|n| n.parse().ok()).unwrap_or(0))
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
    let commits = if task.role.writes() { commits_of(&task) } else { Ok(0) };
    if let Err(why) = commits {
        task.verdict = Some(json!({"needs_you": format!("it stopped without calling report, and {why}")}));
        let _ = task.move_to(Status::NeedsYou, at);
        return task;
    }
    let nothing = if task.role.writes() { (commits == Ok(0)).then_some("it stopped without calling report, and made no commit") } else { reply.trim().is_empty().then_some("it stopped without calling report, and said nothing") };
    if let Some(why) = nothing {
        let lines: Vec<Value> = task.criteria.iter().map(|c| core::criterion_line(c, None, None)).collect();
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
    accepting: super::landing::Accepting,
) -> Result<Value, Refusal> {
    let tasks = with_db(move |conn| ids.into_iter().map(|id| crate::db::tasks::load(conn, &id).ok().flatten().ok_or(id)).collect::<Vec<_>>()).unwrap_or_default();
    let state_dir = crate::store::support_dir();
    let mut items = Vec::new();
    let all = all_tasks();
    // The tasks to land, each with its branch's tip and what it went on from.
    let mut found: Vec<(Task, Option<String>, Vec<Task>)> = Vec::new();
    let mut by_hand: Vec<Task> = Vec::new();
    // What nobody passed of the other work each brings in.
    let mut brought: HashMap<String, Vec<String>> = HashMap::new();
    let tasks = tasks.into_iter().collect::<Result<Vec<Task>, String>>().map_err(|id| Refusal::new(Code::NotFound, format!("no task {id}")))?;
    let mut tasks: Vec<(Task, Vec<Task>)> = tasks.into_iter().map(|task| { let earlier = earlier_work(&task); (task, earlier) }).collect();
    // A task lands after the work it went on from, in whatever order named.
    let named: Vec<String> = tasks.iter().map(|(task, _)| task.id.clone()).collect();
    tasks.sort_by_key(|(_, earlier)| earlier.iter().filter(|from| named.contains(&from.id)).count());
    for (task, earlier) in tasks {
        if task.lead_session != lead {
            return Err(Refusal::new(Code::NotYours, format!("task {} is another session's", task.id)));
        }
        // Plan 101 F3: work the person took on the card lands only while it
        // still waits on them, as it stood when they said yes; a task the
        // lead retried or stopped since does not, nor one with a newer
        // commit (the land itself refuses that).
        let took = task.status == Status::NeedsYou && taken.contains_key(&task.id);
        // Merged by hand already: nothing to bring in, the task just closes.
        if task.status.settled() && task.status != Status::Landed && matches!(merged_already(&state_dir, root, &task), Ok(baaz_core::land::Merged::Yes)) {
            by_hand.push(task);
            continue;
        }
        let ready = took || task.status == Status::Passed || (task.watched && matches!(task.status, Status::Reported | Status::Passed));
        if !ready {
            return Err(Refusal::new(Code::WrongState, format!("task {} is {}; passed work lands, and work that came back without passing when the person says yes on Baaz's card", task.id, task.status.as_str())));
        }
        // What was agreed to is what was said then. A review may have come
        // since (a card was up, the project's check waited): it holds.
        if took {
            let now = super::landing::unproven(&task, &all, &state_dir, root);
            if let Some(now) = now.filter(|now| !now.stands_as(&taken[&task.id].why)) {
                return Err(Refusal::new(Code::WrongState, format!("nothing was landed: how \"{}\" stands changed while the card was up: {}", task.title, now.words())));
            }
        } else if task.status == Status::Passed {
            let open = super::landing::open_at_land(&task, &all, &state_dir, root);
            let new: Vec<String> = open.into_iter().filter(|line| !accepting.covers(line)).collect();
            if !new.is_empty() {
                return Err(super::landing::nobody_passed(&new));
            }
            brought.insert(task.id.clone(), open_before(&task, &all, |from| is_in(&state_dir, root, from)));
        }
        if task.worktree.is_none() {
            return Err(Refusal::new(Code::WrongState, format!("task {} has no branch of its own to land (it worked in the project folder)", task.id)));
        }
        let (worktree, branch) = task_branch(&state_dir, &task);
        let in_already = |from: &Task| from.status == Status::Landed || found.iter().any(|(t, _, before)| t.id == from.id || before.iter().any(|t| t.id == from.id)) || matches!(merged_already(&state_dir, root, from), Ok(baaz_core::land::Merged::Yes));
        let base = land_base(&task, &earlier, in_already);
        items.push(baaz_core::land::Item { task_id: task.id.clone(), branch, base, worktree, accepted: took.then(|| taken[&task.id].tip.clone().unwrap_or_default()) });
        let tip = tip_of(&task);
        found.push((task, tip, earlier));
    }
    // A check Baaz found by itself whose tool is not on this Mac
    // would refuse every land: each task passed its own.
    let missing = baaz_core::checks::missing_tool(&check, root);
    let check = if missing.is_some() { baaz_core::checks::Check::Parse } else { check };
    let mut closed = Vec::new();
    let mut in_by_hand: Vec<String> = Vec::new();
    for task in &by_hand {
        let earlier = came_in(&state_dir, root, tip_of(task).as_deref(), &earlier_work(task));
        closed.push(json!({"task": task.id, "already_merged": true, "saved_as": close_merged(&state_dir, &task.id)?, "note": "its work was in this folder's branch already (merged by hand), so nothing was landed; the task is closed"}));
        in_by_hand.extend(earlier.iter().cloned());
        closed.extend(close_with(&state_dir, earlier, &task.title));
    }
    // What came in with those is closed: it does not land again.
    items.retain(|item| !in_by_hand.contains(&item.task_id));
    found.retain(|(task, ..)| !in_by_hand.contains(&task.id));
    let steps = if items.is_empty() { Vec::new() } else { baaz_core::land::land_skipping(&state_dir, root, &items, skip, &check, CHECK_DEADLINE) };
    let landed: Vec<String> = steps.iter().filter_map(|s| match s { baaz_core::land::Step::Landed { task_id, .. } | baaz_core::land::Step::LandedWithout { task_id, .. } => Some(task_id.clone()), _ => None }).collect();
    let at = now();
    // The work a landed task went on from came in with it: all of it, unless
    // paths were left out or that work has moved on since.
    let whole = |id: &str| steps.iter().any(|s| matches!(s, baaz_core::land::Step::Landed { task_id, .. } if task_id == id));
    let came_in: Vec<(Vec<String>, String)> = found
        .iter()
        .filter(|(t, ..)| landed.contains(&t.id))
        .map(|(task, tip, earlier)| {
            let open: Vec<Task> = earlier.iter().filter(|from| !landed.contains(&from.id)).cloned().collect();
            (came_in(&state_dir, root, tip.as_deref().filter(|_| whole(&task.id)), &open), task.title.clone())
        })
        .collect();
    // Plan 101 V4: what was seen of the screens that came in, and how to
    // see them as they are here.
    let seen: Vec<Value> = found
        .iter()
        .filter(|(task, ..)| landed.contains(&task.id))
        .filter_map(|(task, ..)| {
            let looked = baaz_core::walks::looked(task, &all);
            let sheet = task.judged().map(|verdict| verdict["screens"]["contact_sheet"].clone());
            (!looked.is_empty()).then(|| json!({"task": task.id, "seen": baaz_core::walks::headline(&looked), "before_and_after": sheet, "note": "screens_walk with this task captures them again as they are in this folder now"}))
        })
        .collect();
    let unproven: Vec<String> = items.iter().filter(|item| item.accepted.is_some()).map(|item| item.task_id.clone()).collect();
    let reason = accepting.reason.clone();
    // What came in with those keeps the reason too.
    let with_them: Vec<String> = came_in.iter().flat_map(|(ids, _)| ids.iter().cloned()).collect();
    with_db(move |conn| {
        let all = crate::db::tasks::load_all(conn).unwrap_or_default();
        if let Some(reason) = &reason {
            for from in all.iter().filter(|from| with_them.contains(&from.id) && from.judged().is_some_and(|judged| judged["passed"] == true)) {
                let mut from = from.clone();
                let title = from.title.clone();
                core::take_unreviewed(&mut from, &all, reason, &[], |open| accepting.covers(&format!("- {title}: {open}")));
                super::save_task(conn, &from);
            }
        }
        for task in found.into_iter().map(|(task, ..)| task).filter(|t| landed.contains(&t.id)) {
            // As the row stands now: a review may have marked it meanwhile.
            let mut task = crate::db::tasks::load(conn, &task.id).ok().flatten().unwrap_or(task);
            if task.status != Status::Landed {
                task.status = Status::Passed;
            }
            if let Some(reason) = &reason {
                let title = task.title.clone();
                let brought = brought.get(&task.id).map(Vec::as_slice).unwrap_or_default();
                core::take_unreviewed(&mut task, &all, reason, brought, |open| accepting.covers(&format!("- {title}: {open}")));
            }
            // A refused move (a task already landed) is a no-op by design
            // (`Task::move_to` keeps the status); the save still records
            // the `Passed` set above.
            let _ = task.move_to(Status::Landed, at);
            super::save_task(conn, &task);
        }
    });
    for (ids, with) in came_in {
        closed.extend(close_with(&state_dir, ids, &with));
    }
    let rows: Vec<Value> = steps
        .iter()
        .map(|step| match step {
            baaz_core::land::Step::Landed { task_id, branch, saved, left_modified } if unproven.contains(task_id) => {
                left_modified_note(json!({"task": task_id, "landed": branch, "saved_as": saved, "note": "the person landed it though it had not passed; say so, and never call it checked"}), left_modified)
            }
            baaz_core::land::Step::Landed { task_id, branch, saved, left_modified } => left_modified_note(json!({"task": task_id, "landed": branch, "saved_as": saved}), left_modified),
            baaz_core::land::Step::LandedWithout { task_id, branch, saved, skipped, left_modified } => left_modified_note(json!({"task": task_id, "landed": branch, "saved_as": saved, "left_on_branch": skipped, "note": format!("landed without {}: the worker's change to those files stays on {branch}; the person's edits there are untouched", skipped.join(", "))}), left_modified),
            baaz_core::land::Step::Overlap { task_id, paths } => land_overlap(task_id, paths),
            baaz_core::land::Step::Conflict { task_id, files } => json!({"task": task_id, "conflict": files, "note": "stopped; nothing was resolved and the change stays on the task's branch. Ask the person how to go on; never apply it by hand"}),
            baaz_core::land::Step::CheckFailed { task_id, tail, kept } if kept.is_empty() => json!({"task": task_id, "check_failed": check.describe(), "tail": tail}),
            baaz_core::land::Step::CheckFailed { task_id, tail, kept } => json!({"task": task_id, "check_failed": check.describe(), "tail": tail, "edited_meanwhile": kept, "note": "nothing was committed. The person edited these files while the check ran, so they were left as they are, with the task's change still in them. Tell the person"}),
            baaz_core::land::Step::Refused { task_id, why } => json!({"task": task_id, "refused": why}),
        })
        .chain(closed)
        .collect();
    let mut answer = json!({"steps": rows, "check": check.describe()});
    if !seen.is_empty() {
        answer["screens"] = json!(seen);
    }
    if let Some(tool) = missing {
        answer["check_note"] = json!(format!("{tool} is not installed here, so the project's own tests did not run after the land; say so"));
    }
    Ok(answer)
}

/// Which of the open tasks `earlier` are in `root`'s branch, now that work
/// that went on from them is: those whose own work is all there, and those
/// `tip` (what came in, whole) was built on. Blocking.
fn came_in(state_dir: &std::path::Path, root: &std::path::Path, tip: Option<&str>, earlier: &[Task]) -> Vec<String> {
    let built_on = |from: &Task| tip.zip(tip_of(from)).and_then(|(tip, own)| lead_git(root, &["rev-list", "--count", &format!("{tip}..{own}")]).ok().flatten()).is_some_and(|ahead| ahead == "0");
    let open = earlier.iter().filter(|from| from.status.settled() && from.status != Status::Landed);
    open.filter(|from| built_on(from) || matches!(merged_already(state_dir, root, from), Ok(baaz_core::land::Merged::Yes))).map(|from| from.id.clone()).collect()
}

/// Close the tasks that came in with the task called `with`. Blocking.
fn close_with(state_dir: &std::path::Path, ids: Vec<String>, with: &str) -> Vec<Value> {
    ids.into_iter()
        .filter_map(|id| match close_merged(state_dir, &id) {
            Ok(saved) => Some(json!({"task": id, "landed_with": with, "saved_as": saved, "note": "the task that went on from it landed, and what it committed with it; saved_as names files it never committed"})),
            Err(why) => {
                crate::baaz_log!("orchestra: {id} came in with a later task but stays open ({})", why.message);
                None
            }
        })
        .collect()
}

/// Whether `task`'s work is in `root`'s branch already
/// ([`baaz_core::land::merged`]). Blocking.
pub(super) fn merged_already(state_dir: &std::path::Path, root: &std::path::Path, task: &Task) -> Result<baaz_core::land::Merged, String> {
    let (_, branch) = task_branch(state_dir, task);
    if branch.is_empty() {
        return Err("it has no branch of its own".into());
    }
    // Work it went on from that landed first may have been edited since.
    let base = land_base(task, &earlier_work(task), |from| from.status == Status::Landed);
    baaz_core::land::merged(root, base.as_deref(), &branch)
}

/// Close a task whose work was merged by hand: Landed, its worktree
/// archived (its branch stays, and anything uncommitted is in the ref this
/// answers). The row is read again, so a worker started on it meanwhile
/// keeps it open. Blocking.
fn close_merged(state_dir: &std::path::Path, id: &str) -> Result<Option<String>, Refusal> {
    let key = id.to_owned();
    let task = with_db(move |conn| {
        let mut task = crate::db::tasks::load(conn, &key).ok().flatten().ok_or_else(|| Refusal::new(Code::NotFound, format!("no task {key}")))?;
        task.close_merged(now())?;
        super::save_task(conn, &task);
        Ok(task)
    })
    .unwrap_or_else(|| Err(Refusal::new(Code::WrongState, "Baaz's database is not open")))?;
    let Some(worktree) = task_branch(state_dir, &task).0 else { return Ok(None) };
    match baaz_core::worktrees::one_at_a_time(|| baaz_core::worktrees::archive(state_dir, &worktree, &task.id)) {
        Ok(archived) => Ok(archived.snapshot.and_then(|snapshot| snapshot.reference)),
        Err(why) => {
            crate::baaz_log!("orchestra: {id} is merged, but its worktree stays ({why})");
            Ok(None)
        }
    }
}

/// `task_merged` (and the person's Mark as merged): close `id` once all its
/// work is in `root`'s branch, else refuse with the paths that are not.
/// `lead`: whose task it must be. Blocking.
pub(super) fn mark_merged(id: &str, lead: Option<&str>, root: &std::path::Path) -> Result<Value, Refusal> {
    let key = id.to_owned();
    let task = with_db(move |conn| crate::db::tasks::load(conn, &key).ok().flatten()).flatten().ok_or_else(|| Refusal::new(Code::NotFound, format!("no task {id}")))?;
    if lead.is_some_and(|lead| lead != task.lead_session) {
        return Err(Refusal::new(Code::NotYours, format!("task {id} is another session's")));
    }
    // Refuses a running or a landed one before git is asked.
    task.clone().close_merged(now())?;
    let state_dir = crate::store::support_dir();
    match merged_already(&state_dir, root, &task) {
        Ok(baaz_core::land::Merged::Yes) => {
            let earlier = came_in(&state_dir, root, tip_of(&task).as_deref(), &earlier_work(&task));
            let saved = close_merged(&state_dir, id)?;
            let with = close_with(&state_dir, earlier, &task.title);
            let mut answer = json!({"task": id, "status": Status::Landed.as_str(), "note": "its work is in this folder's branch; the task is closed and its worktree is put away (its branch stays)"});
            if !with.is_empty() {
                answer["closed_with_it"] = json!(with);
            }
            if let Some(reference) = saved {
                answer["saved_as"] = json!(reference);
                answer["saved_note"] = json!("files it never committed are in this ref; they were not merged");
            }
            Ok(answer)
        }
        Ok(baaz_core::land::Merged::Nothing) => Err(Refusal::new(Code::WrongState, format!("task {id} committed nothing, so there is nothing to have merged; {} ends it", names::TASK_STOP))),
        Ok(baaz_core::land::Merged::Differs(paths)) => Err(Refusal::new(Code::WrongState, format!("task {id} is not all merged: this folder's HEAD differs from its branch in {}. Nothing was closed; {} brings the work in", paths.join(", "), names::TASK_LAND))),
        Err(why) => Err(Refusal::new(Code::WrongState, format!("Baaz could not tell whether task {id} is merged ({why})"))),
    }
}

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
        assert_eq!(carried["skipped"], json!({"ignored": {"count": 1, "such_as": ["dist/"]}}));
        assert_eq!(carried["from"], json!(head));
        baaz_core::db::close(baaz_core::db::path_in(&state));
        let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", &worktree.path.to_string_lossy()]).output();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Plan 101 F11: a brief (or AGENTS.md) that names a file git leaves
    /// out of the worktree is said to the lead, and the worker is told where
    /// to read it; what a worktree makes itself is not worth a word.
    #[test]
    fn a_brief_naming_an_ignored_file_gets_a_warning() {
        let dir = std::env::temp_dir().join(format!("baaz-task-ignored-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lead/data")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let (root, state) = (dir.join("lead"), dir.join("state"));
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "data/\n.env*\ndist/\nnotes.md\n*.jpg\nshots/\n!docs/shots/\n").unwrap();
        std::fs::write(root.join("AGENTS.md"), "Settings are in `.env.testing`. Built files go to dist/. Show the shots: see docs/design/DESIGN.md.\n").unwrap();
        // Named by a document AGENTS.md points at, from where that stands.
        std::fs::create_dir_all(root.join("docs/design")).unwrap();
        std::fs::create_dir_all(root.join("docs/shots")).unwrap();
        std::fs::write(root.join("docs/design/DESIGN.md"), "Match [the guide](../shots/desktop.jpg).\n").unwrap();
        std::fs::write(root.join("docs/shots/list.md"), "kept\n").unwrap();
        std::fs::create_dir_all(root.join("guide")).unwrap();
        std::fs::write(root.join("guide/README.md"), "kept\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", "first"]);
        std::fs::create_dir_all(root.join("dist")).unwrap();
        for file in ["guide/a.jpg", "guide/b.jpg", "guide/.x.jpg", "data/trip.json", ".env.testing", ".env", "dist/a.js", "notes.md", "docs/shots/desktop.jpg", "docs/shots/mobile.jpg", "shots/a.txt"] {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            std::fs::write(root.join(file), "x\n").unwrap();
        }
        let mut task = Task { prompt: "Read data/trip.json and my-notes.md, match guide/, then build dist/a.js".into(), ..queued_writer() };
        let (worktree, carried) = cut_writer_worktree(&mut task, &state, &root, None, "baaz/").expect("cut");
        assert_eq!(carried["not_in_the_worktree"]["files"], json!([{"path": ".env.testing", "why": "ignored", "named_in": "AGENTS.md"}, {"path": "data", "why": "ignored", "named_in": "the task"}, {"path": "docs/shots/desktop.jpg", "why": "ignored", "named_in": "docs/design/DESIGN.md"}, {"path": "guide/a.jpg", "why": "ignored", "named_in": "the task", "and_more_there": 1}]), "{carried}");
        assert_eq!(carried["skipped"]["ignored"]["count"], 11, "{carried}");
        assert_eq!(carried["skipped"]["ignored"]["such_as"][0], "guide/ (3)", "the folder that holds most: {carried}");
        assert!(task.inputs.iter().any(|i| not_there(i) == Some("data") && i.contains(&*root.to_string_lossy())), "{:?}", task.inputs);
        // Its setup brought one of them.
        std::fs::write(worktree.path.join(".env.testing"), "x\n").unwrap();
        drop_found(&mut task.inputs, &worktree.path);
        assert_eq!(task.inputs.iter().filter_map(|i| not_there(i)).collect::<Vec<_>>(), ["data", "docs/shots/desktop.jpg", "guide/a.jpg"]);
        // One of an ignored folder was copied; the brief names another.
        std::fs::create_dir_all(worktree.path.join("data")).unwrap();
        std::fs::write(root.join("data/days.json"), "x\n").unwrap();
        std::fs::write(worktree.path.join("data/days.json"), "x\n").unwrap();
        let named = named_but_missing(&task, &root, &worktree.path, &[("data/".into(), "ignored".into())]);
        assert_eq!(named.iter().map(|one| one.path.as_str()).collect::<Vec<_>>(), ["data/trip.json"]);
        // One that goes on from other work is told the same.
        let mut next = Task { id: "task-0000next".into(), continues: Some("main".into()), prompt: "Read data/trip.json".into(), ..queued_writer() };
        let (after, carried) = cut_writer_worktree(&mut next, &state, &root, None, "baaz/").expect("cut");
        assert!(carried["not_in_the_worktree"]["files"].as_array().is_some_and(|files| files.iter().any(|f| f["path"] == "data")), "{carried}");
        let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", &after.path.to_string_lossy()]).output();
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
        let wake = wake_text(&[judged], &[]);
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
            provider: "codex".into(),
            title: "Build packs".into(),
            ..Task::blank()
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
            worktree: Some(wt.to_string_lossy().into_owned()),
            status: Status::Reported,
            title: "Build packs".into(),
            check: Some("true".into()),
            scope: vec!["src/".into()],
            report: Some(json!({"result": "done"})),
            base: Some(base.to_owned()),
            fixups: 1,
            started_at: Some(0),
            ..Task::blank()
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
        // The person said yes to the check three hours after the report: its
        // worker has used the half hour it worked, and no more.
        let mut waited = failing(None);
        let hour = 3_600_000;
        (waited.started_at, waited.updated_at) = (Some(now() - 3 * hour - hour / 2), now() - 3 * hour);
        let (judged, _) = judge_found(waited, Some(&root));
        let used = (now() - judged.started_at.unwrap()) / 60_000;
        assert!((29..=31).contains(&used), "{used} minutes used");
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

    /// Plan 101 F7: git that never answers (its folder's `HEAD` is a pipe
    /// nobody writes to) is Baaz's trouble, said as that: never "there is no
    /// commit", never a fix-up, and the work can still be landed.
    #[test]
    fn a_timed_out_git_read_is_not_no_commit() {
        let (dir, root) = lead("unread");
        let head = git(&root, &["rev-parse", "HEAD"]);
        let wt = worker(&dir, &root, &head);
        std::fs::write(wt.join("src/app.js"), "two\n").unwrap();
        commit(&wt, "work");
        let pipe = PathBuf::from(git(&wt, &["rev-parse", "--absolute-git-dir"])).join("HEAD");
        std::fs::remove_file(&pipe).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        let mut unread = task(&wt, &head);
        unread.fixups = 0;
        assert!(commits_of(&unread).unwrap_err().contains("could not read the worktree"));
        let (judged, fixup) = judge_found(unread, Some(&root));
        assert_eq!((fixup, judged.status), (None, Status::NeedsYou), "{:?}", judged.verdict);
        let verdict = judged.verdict.clone().unwrap();
        assert!(verdict["cause"].as_str().unwrap_or_default().contains("could not read the worktree"), "{verdict}");
        assert!(verdict["commits"].is_null() && !verdict.to_string().contains("no commit"), "{verdict}");
        assert!(crate::orchestra::landing::unproven(&judged, &[], &dir, &root).is_some(), "the person can still take it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The card a yes is given on says what is not in the work, and what
    /// else comes with it.
    #[test]
    fn the_card_names_what_a_yes_leaves_out_and_brings_in() {
        let (dir, root) = lead("card-words");
        let head = git(&root, &["rev-parse", "HEAD"]);
        let words = |more: Value| {
            let mut verdict = json!({"needs_you": "spent 2100 of 2000 tokens", "judged": {"commits": 2, "passed": true, "check": "npm test"}});
            verdict.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            let mut task = Task { verdict: Some(verdict), ..task(&root, &head) };
            task.status = Status::NeedsYou;
            crate::orchestra::landing::unproven(&task, &[], &dir, &root).unwrap().words()
        };
        let start = "Baaz stopped it before it reported: spent 2100 of 2000 tokens. What it committed passes npm test.";
        assert_eq!(words(json!({})), start);
        assert_eq!(words(json!({"preserved": {"ref": "r", "files": ["a.css"]}})), format!("{start} It never committed a.css, so that is not in this; it is saved."));
        assert_eq!(words(json!({"preserved": {"ref": "r", "files": ["a.css", "b.css"]}})), format!("{start} It never committed 2 files, so those are not in this; they are saved."));
        assert_eq!(words(json!({"preserve_failed": "its uncommitted files could not be saved"})), format!("{start} Not in this: its uncommitted files could not be saved."));
        let judged = json!({"commits": 1, "passed": true, "check": "npm test", "brings_in": ["“Phase C”, which did not pass (npm test failed)"]});
        assert_eq!(words(json!({"judged": judged})), format!("{start} It brings in “Phase C”, which did not pass (npm test failed)."));
        let lines = json!([{"criterion": "tests pass", "state": "met", "by": "the check, npm test"}, {"criterion": "the review \"C\"", "state": "not met", "by": "the reviewer (C): hold · 2 P0"}, {"criterion": "calm", "state": "for you to judge", "by": "you"}]);
        let judged = json!({"commits": 1, "passed": true, "check": "npm test", "criteria": lines});
        assert_eq!(words(json!({"judged": judged})), format!("{start} Nobody has passed: the review \"C\" (the reviewer (C): hold · 2 P0)."), "a yes is to that too");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn judged_with(verdict: Value) -> Task {
        let mut task = task(Path::new("/nowhere"), "HEAD");
        task.verdict = Some(verdict);
        task
    }

    /// Plan 101 F9: a failure that is only the scope's is its own state. The
    /// check's lines stand as the check left them, and no fix-up turn goes
    /// to a worker whose scope may be what is wrong.
    #[test]
    fn a_scope_only_failure_keeps_the_check_lines() {
        let (dir, root) = lead("scope-only");
        let head = git(&root, &["rev-parse", "HEAD"]);
        let wt = worker(&dir, &root, &head);
        std::fs::write(wt.join("README.md"), "mine\n").unwrap();
        commit(&wt, "out of scope");
        let criteria = vec![core::Criterion { text: "the tests pass".into(), proof: core::Proof::Check }];
        let writer = |check: &str| Task { criteria: criteria.clone(), check: Some(check.into()), fixups: 0, ..task(&wt, &head) };
        let run = |check: &str| judge(writer(check), Some(&root), Ok(baaz_core::checks::Check::Command(check.into())));
        let (judged, fixup) = run("true");
        assert_eq!((fixup, judged.status, judged.out_of_scope()), (None, Status::NeedsYou, vec!["README.md".to_owned()]), "{:?}", judged.verdict);
        assert_eq!(judged.verdict.as_ref().unwrap()["criteria"][0]["state"], "met");
        // With a failing check too it is the worker's to fix, as before.
        let (judged, fixup) = run("false");
        assert!(fixup.is_some_and(|text| text.contains("README.md") && text.contains("`false`")));
        assert_eq!((judged.status, judged.verdict.as_ref().unwrap().get("out_of_scope")), (Status::Running, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Plan 101 F9: what a branch holds of another's work is the work of the
    /// one who made it. One whose work somebody merged is still judged on its
    /// own files, by a merge or a fast-forward; two that both merged a third
    /// brought in that one, not each other.
    #[test]
    fn merged_work_belongs_to_the_one_who_made_it() {
        let (dir, root) = lead("whose");
        let head = git(&root, &["rev-parse", "HEAD"]);
        let writer = |name: &str| {
            let wt = dir.join(name);
            git(&root, &["worktree", "add", "-q", "-b", name, &wt.to_string_lossy(), &head]);
            Task { id: name.into(), title: name.into(), ..task(&wt, &head) }
        };
        let place = |of: &Task| PathBuf::from(of.worktree.clone().unwrap());
        let adds = |of: &Task, file: &str| {
            std::fs::write(place(of).join(file), format!("{file}\n")).unwrap();
            commit(&place(of), file);
        };
        let merge = |of: &Task, other: &str| drop(git(&place(of), &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "merge", "-q", "--no-edit", other]));
        let all = ["a", "b", "third", "ahead", "late"].map(writer);
        let [a, b, third, ahead, late] = &all;
        adds(a, "a.md");
        adds(b, "b.md");
        merge(b, "a");
        // `ahead` has nothing of its own yet, so its merge only moves it.
        adds(third, "third.md");
        merge(ahead, "third");
        adds(ahead, "ahead.md");
        adds(late, "late.md");
        merge(late, "third");
        let brought = |of: &Task| merged_in(of, &all).unwrap().iter().map(|merged| merged.from.id.clone()).collect::<Vec<_>>();
        assert_eq!(brought(b), ["a"]);
        assert_eq!(brought(a), Vec::<String>::new(), "b merged it, and brought nothing to it");
        assert_eq!(brought(third), Vec::<String>::new(), "nor did the one that only moved to it");
        assert_eq!([brought(ahead), brought(late)], [["third"], ["third"]], "not each other");
        // Each of two merged some of the same work, and one of them the
        // other before that.
        let [x, y] = &["x", "y"].map(writer);
        let all = [third.clone(), x.clone(), y.clone()];
        let brought = |of: &Task| merged_in(of, &all).unwrap().iter().map(|merged| merged.from.id.clone()).collect::<Vec<_>>();
        adds(y, "y.md");
        merge(x, "y");
        adds(x, "fast-forward button");
        merge(y, "third");
        adds(y, "y2.md");
        merge(x, "third");
        assert_eq!(brought(x), ["third", "y"]);
        // A land names both, whatever became of them.
        let stopped = [Task { status: Status::Stopped, ..third.clone() }, x.clone(), Task { status: Status::Running, ..y.clone() }];
        assert_eq!(open_before(x, &stopped, |_| false), ["- third: its work (not passed: it is stopped)", "- y: its work (not over: it is running)"]);
        assert!(brings_unproven(x, &stopped).contains(&"“y”, which is not finished".to_owned()));
        // Nor does its maker lose it by moving to the one who merged it, or
        // with the worktree it was made in, made anew since.
        merge(x, "y");
        merge(y, "x");
        assert_eq!(tip_of(x), tip_of(y));
        assert_eq!((brought(x), brought(y)), (vec!["third".to_owned(), "y".to_owned()], vec!["third".to_owned(), "x".to_owned()]));
        git(&root, &["worktree", "remove", "--force", third.worktree.as_deref().unwrap()]);
        git(&root, &["worktree", "add", "-q", third.worktree.as_deref().unwrap(), "third"]);
        assert_eq!(brought(x), ["third", "y"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What git calls a step in a worktree's log, and whether it made the
    /// commit it is about.
    #[test]
    fn a_step_that_only_moves_makes_no_commit() {
        for how in ["commit: add fast-forward: button", "commit (amend): x", "commit (merge): x", "merge a: Merge made by the 'ort' strategy.", "pull -q --rebase ../main o (pick): x", "rebase (pick): x", "cherry-pick: x", "revert: x"] {
            assert!(makes_commit(how), "{how}");
        }
        for how in ["", "merge a: Fast-forward", "pull: Fast-forward", "pull -q --rebase ../main o (start): checkout fb61cae", "rebase (finish): returning to refs/heads/w", "reset: moving to HEAD", "checkout: moving from a to b"] {
            assert!(!makes_commit(how), "{how}");
        }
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
