//! `task_land` (docs/85 14.8, D-Q6 idea 8; docs/90 5.1): replay finished
//! tasks' changes onto the lead's branch one at a time, with the check after
//! each.
//!
//! * **Only the worker's change lands.** A writer's branch starts at its base
//!   (a snapshot of the lead's uncommitted work, [`crate::worktrees::lead_state`]),
//!   so a merge of the branch would commit that snapshot — the person's own
//!   untracked files — into their branch. Instead `base..branch` is replayed
//!   (`git diff --binary base branch | git apply --3way --index`) and only
//!   the replayed paths are committed (`git commit --only`).
//! * **The lead may have uncommitted work** (the case 5.1 exists for): a land
//!   is refused, naming the paths, only when the replay touches one of them.
//!   The person's other edits stay uncommitted and their untracked files stay
//!   untracked.
//! * Each branch's worktree is saved first ([`crate::worktrees::archive`]:
//!   its uncommitted work, when it has any, to `refs/baaz/preserved/<task id>`
//!   — a clean one, ignored files aside, leaves no ref (docs/90 5.10) —
//!   the folder removed, the branch kept), so nothing a worker did is lost
//!   whatever happens next.
//! * The check runs one at a time per project ([`crate::checks::one_at_a_time`]),
//!   with the done-checks of the same project's workers.
//! * The check runs on the replayed tree; only a passing check commits it. A
//!   conflict or a failing check puts the replayed paths back as they were
//!   (history is never rewritten) and stops, naming the conflicted files or
//!   the check's tail. Never resolved here.
//! * After a clean land the branch is deleted (`-D`: it is never merged as
//!   such); the saved ref stays.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::checks::Check;

/// One branch to land.
#[derive(Clone, Debug)]
pub struct Item {
    pub task_id: String,
    pub branch: String,
    /// What the worker started from (the task's base, docs/90 5.1): only
    /// `base..branch` lands. `None` (a task from before 5.1): the branch's
    /// merge-base with the lead's `HEAD`.
    pub base: Option<String>,
    /// Its worktree, when one of Baaz's.
    pub worktree: Option<crate::worktrees::Worktree>,
}

/// What happened to one item. The run stops at the first that is not
/// [`Step::Landed`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Landed { task_id: String, branch: String, saved: Option<String> },
    Conflict { task_id: String, files: Vec<String> },
    CheckFailed { task_id: String, tail: String },
    Refused { task_id: String, why: String },
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").current_dir(dir).args(args).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// `git <args>` with `input` on its stdin (bytes: a binary patch).
fn git_fed(dir: &Path, args: &[&str], input: &[u8]) -> Result<(), String> {
    let mut child = Command::new("git").current_dir(dir).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()) }
}

fn nul_list(text: &str) -> Vec<String> {
    text.split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect()
}

/// The paths the lead folder holds uncommitted work in: tracked changes,
/// staged or not, and untracked files (not ignored ones).
pub fn dirty_paths(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git").current_dir(root).args(["status", "--porcelain=v1", "-z", "--untracked-files=all", "--no-renames"]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).split('\0').filter(|e| e.len() > 3).map(|e| e[3..].to_owned()).collect())
}

/// Put `paths` back as `HEAD` has them (index and files), removing the ones
/// that did not exist before the replay (`existed`). Only ever called on
/// paths that held no uncommitted work.
fn put_back(root: &Path, paths: &[String], existed: &[bool]) {
    let mut args = vec!["reset", "-q", "HEAD", "--"];
    args.extend(paths.iter().map(String::as_str));
    let _ = git(root, &args);
    for (path, existed) in paths.iter().zip(existed) {
        let in_head = git(root, &["cat-file", "-e", &format!("HEAD:{path}")]).is_ok();
        if in_head {
            let _ = git(root, &["checkout", "-q", "HEAD", "--", path]);
        } else if !existed {
            let _ = std::fs::remove_file(root.join(path));
        }
    }
}

/// Land `items` into `root`'s checked-out branch (blocking).
pub fn land(state_dir: &Path, root: &Path, items: &[Item], check: &Check, deadline: Duration) -> Vec<Step> {
    let mut out = Vec::new();
    let root: PathBuf = git(root, &["rev-parse", "--show-toplevel"]).map(PathBuf::from).unwrap_or_else(|_| root.to_path_buf());
    let root = root.as_path();
    for item in items {
        let refused = |why: String| Step::Refused { task_id: item.task_id.clone(), why };
        let Ok(tip) = git(root, &["rev-parse", "--verify", &format!("{}^{{commit}}", item.branch)]) else {
            out.push(refused(format!("its branch {} is gone", item.branch)));
            return out;
        };
        let base = match item.base.clone().filter(|b| !b.is_empty()) {
            Some(base) => base,
            None => match git(root, &["merge-base", "HEAD", &tip]) {
                Ok(base) => base,
                Err(why) => {
                    out.push(refused(format!("its branch shares no history with this folder: {why}")));
                    return out;
                }
            },
        };
        let paths = git(root, &["diff", "--name-only", "--no-renames", "-z", &base, &tip]).map(|s| nul_list(&s)).unwrap_or_default();
        if paths.is_empty() {
            out.push(refused("its branch changes nothing since it started".into()));
            return out;
        }
        // The person's uncommitted work stays theirs: refuse only when the
        // replay would touch it.
        let dirty = match dirty_paths(root) {
            Ok(dirty) => dirty,
            Err(why) => {
                out.push(refused(format!("git could not read the folder's state: {why}")));
                return out;
            }
        };
        let clash: Vec<String> = paths.iter().filter(|p| dirty.iter().any(|d| d == *p || d.strip_suffix('/').is_some_and(|dir| p.starts_with(&format!("{dir}/"))))).cloned().collect();
        if !clash.is_empty() {
            out.push(refused(format!("the project has uncommitted changes in files this task also changed: {}; commit or stash them first", clash.join(", "))));
            return out;
        }
        // Save the work before anything moves.
        let saved = match &item.worktree {
            Some(worktree) => match crate::worktrees::archive(state_dir, worktree, &item.task_id) {
                Ok(archived) => archived.snapshot.and_then(|s| s.reference),
                Err(why) => {
                    out.push(refused(format!("its worktree could not be saved: {why}")));
                    return out;
                }
            },
            None => None,
        };
        let patch = match Command::new("git").current_dir(root).args(["diff", "--binary", "--no-renames", "--full-index", &base, &tip]).output() {
            Ok(o) if o.status.success() => o.stdout,
            Ok(o) => {
                out.push(refused(format!("git could not read its change: {}", String::from_utf8_lossy(&o.stderr).trim())));
                return out;
            }
            Err(why) => {
                out.push(refused(format!("git could not read its change: {why}")));
                return out;
            }
        };
        let existed: Vec<bool> = paths.iter().map(|p| root.join(p).symlink_metadata().is_ok()).collect();
        if let Err(why) = git_fed(root, &["apply", "--3way", "--index", "--whitespace=nowarn", "-"], &patch) {
            let files: Vec<String> = git(root, &["diff", "--name-only", "-z", "--diff-filter=U"]).map(|s| nul_list(&s)).unwrap_or_default();
            put_back(root, &paths, &existed);
            if files.is_empty() {
                out.push(refused(format!("git refused to apply its change: {why}")));
            } else {
                out.push(Step::Conflict { task_id: item.task_id.clone(), files });
            }
            return out;
        }
        let (passed, tail) = match check {
            Check::Command(command) => {
                let outcome = crate::checks::one_at_a_time(root, || crate::checks::run(root, command, deadline));
                (outcome.passed, outcome.tail)
            }
            Check::Parse => match crate::checks::parse_files(root, &paths) {
                Ok(()) => (true, String::new()),
                Err(why) => (false, why),
            },
        };
        if !passed {
            put_back(root, &paths, &existed);
            out.push(Step::CheckFailed { task_id: item.task_id.clone(), tail });
            return out;
        }
        let message = format!("Land {} (task {})", item.branch, item.task_id);
        let mut args = vec!["-c", "user.name=Baaz", "-c", "user.email=baaz@localhost", "commit", "-q", "--no-edit", "-m", &message, "--only", "--"];
        args.extend(paths.iter().map(String::as_str));
        if let Err(why) = git(root, &args) {
            put_back(root, &paths, &existed);
            out.push(refused(format!("the change could not be committed: {why}")));
            return out;
        }
        let _ = git(root, &["branch", "-D", &item.branch]);
        out.push(Step::Landed { task_id: item.task_id.clone(), branch: item.branch.clone(), saved });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("baaz-land-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]).unwrap();
        git(&dir, &["config", "user.email", "t@example.invalid"]).unwrap();
        git(&dir, &["config", "user.name", "T"]).unwrap();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git(&dir, &["add", "-A"]).unwrap();
        git(&dir, &["commit", "-qm", "init"]).unwrap();
        dir
    }

    fn branch(dir: &Path, name: &str, file: &str, text: &str) {
        git(dir, &["checkout", "-q", "-b", name, "main"]).unwrap();
        std::fs::write(dir.join(file), text).unwrap();
        git(dir, &["add", "-A"]).unwrap();
        git(dir, &["commit", "-qm", name]).unwrap();
        git(dir, &["checkout", "-q", "main"]).unwrap();
    }

    fn item(id: &str, branch: &str) -> Item {
        Item { task_id: id.into(), branch: branch.into(), base: None, worktree: None }
    }

    /// docs/85 14.8 on a temp repository: two branches land one at a time
    /// and their branches go; a conflict stops with the file named and
    /// leaves main as it was; a failing check aborts its merge.
    #[test]
    fn branches_land_one_at_a_time_and_a_conflict_stops_with_the_files() {
        let dir = repo();
        let state = dir.join(".state");
        branch(&dir, "baaz/t1", "b.txt", "b\n");
        branch(&dir, "baaz/t2", "c.txt", "c\n");
        let steps = land(&state, &dir, &[item("t1", "baaz/t1"), item("t2", "baaz/t2")], &Check::Command("test -f a.txt".into()), Duration::from_secs(30));
        assert!(matches!(steps.as_slice(), [Step::Landed { .. }, Step::Landed { .. }]), "{steps:?}");
        assert!(dir.join("b.txt").exists() && dir.join("c.txt").exists());
        assert!(git(&dir, &["rev-parse", "--verify", "baaz/t1"]).is_err(), "a landed branch is deleted");

        branch(&dir, "baaz/t3", "a.txt", "three\n");
        branch(&dir, "baaz/t4", "a.txt", "four\n");
        let head = git(&dir, &["rev-parse", "HEAD"]).unwrap();
        let steps = land(&state, &dir, &[item("t3", "baaz/t3"), item("t4", "baaz/t4")], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[0], Step::Landed { .. }));
        assert_eq!(steps[1], Step::Conflict { task_id: "t4".into(), files: vec!["a.txt".into()] });
        assert!(git(&dir, &["status", "--porcelain", "--untracked-files=no"]).unwrap().is_empty(), "the conflict was aborted, never resolved");
        assert_ne!(git(&dir, &["rev-parse", "HEAD"]).unwrap(), head);
        assert!(git(&dir, &["rev-parse", "--verify", "baaz/t4"]).is_ok(), "an unlanded branch stays");

        branch(&dir, "baaz/t5", "d.txt", "d\n");
        let before = git(&dir, &["rev-parse", "HEAD"]).unwrap();
        let steps = land(&state, &dir, &[item("t5", "baaz/t5")], &Check::Command("false".into()), Duration::from_secs(30));
        assert!(matches!(&steps[0], Step::CheckFailed { .. }));
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]).unwrap(), before, "a failing check commits nothing");
        assert!(!dir.join("d.txt").exists());

        // docs/90 5.1: uncommitted work refuses a land only when the land
        // would touch it, and says which file.
        std::fs::write(dir.join("a.txt"), "dirty\n").unwrap();
        let steps = land(&state, &dir, &[item("t4", "baaz/t4")], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[0], Step::Refused { why, .. } if why.contains("a.txt")), "{steps:?}");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "dirty\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn status(dir: &Path) -> Vec<String> {
        let out = Command::new("git").current_dir(dir).args(["status", "--porcelain", "--untracked-files=all"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect()
    }

    /// docs/90 5.1 (F-071, review P0-4): a worker cut from a dirty lead's
    /// snapshot lands only its own change, in one commit; the lead's tracked
    /// edit stays uncommitted and its untracked file untracked; a worker edit
    /// to a path the lead holds uncommitted work in is refused by name.
    #[test]
    fn a_land_on_a_dirty_lead_carries_only_the_workers_change() {
        let dir = repo();
        let state = dir.join(".git").join("baaz-state");
        std::fs::write(dir.join("a.txt"), "lead edit\n").unwrap();
        std::fs::write(dir.join("u.txt"), "untracked\n").unwrap();
        let lead = crate::worktrees::lead_state(&dir).unwrap();
        assert_ne!(lead.commit, lead.head, "the dirty lead has a snapshot");
        let before = git(&dir, &["rev-parse", "HEAD"]).unwrap();

        let wt = dir.with_extension("wt1");
        git(&dir, &["worktree", "add", "-q", "-b", "baaz/w1", wt.to_str().unwrap(), &lead.commit]).unwrap();
        assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "lead edit\n", "the worker sees the lead's edit");
        assert!(wt.join("u.txt").is_file(), "and its untracked file");
        std::fs::write(wt.join("c.txt"), "worker\n").unwrap();
        git(&wt, &["add", "-A"]).unwrap();
        git(&wt, &["-c", "user.name=W", "-c", "user.email=w@example.invalid", "commit", "-qm", "worker"]).unwrap();
        git(&dir, &["worktree", "remove", "--force", wt.to_str().unwrap()]).unwrap();

        let w1 = Item { task_id: "w1".into(), branch: "baaz/w1".into(), base: Some(lead.commit.clone()), worktree: None };
        let steps = land(&state, &dir, &[w1], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[0], Step::Landed { .. }), "{steps:?}");
        assert_eq!(git(&dir, &["rev-parse", "HEAD~1"]).unwrap(), before, "one commit");
        assert_eq!(git(&dir, &["show", "--name-only", "--format=", "HEAD"]).unwrap(), "c.txt", "only the worker's change landed");
        assert_eq!(status(&dir), vec![" M a.txt".to_owned(), "?? u.txt".to_owned()], "the lead's edit is still uncommitted, its file still untracked");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "lead edit\n");
        assert!(git(&dir, &["rev-parse", "--verify", "baaz/w1"]).is_err(), "the landed branch is deleted");

        // A worker that edits the lead's dirty file: refused, by name.
        let lead = crate::worktrees::lead_state(&dir).unwrap();
        let wt = dir.with_extension("wt2");
        git(&dir, &["worktree", "add", "-q", "-b", "baaz/w2", wt.to_str().unwrap(), &lead.commit]).unwrap();
        std::fs::write(wt.join("a.txt"), "worker edit\n").unwrap();
        git(&wt, &["-c", "user.name=W", "-c", "user.email=w@example.invalid", "commit", "-qam", "worker"]).unwrap();
        git(&dir, &["worktree", "remove", "--force", wt.to_str().unwrap()]).unwrap();
        let head = git(&dir, &["rev-parse", "HEAD"]).unwrap();
        let w2 = Item { task_id: "w2".into(), branch: "baaz/w2".into(), base: Some(lead.commit), worktree: None };
        let steps = land(&state, &dir, &[w2], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[0], Step::Refused { why, .. } if why.contains("a.txt")), "{steps:?}");
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]).unwrap(), head, "nothing committed");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "lead edit\n", "the lead's edit untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
