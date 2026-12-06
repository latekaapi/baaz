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
//!   stops with [`Step::Overlap`], naming the paths, only when the replay
//!   touches one of them. The person's other edits stay uncommitted and their
//!   untracked files stay untracked.
//! * **Landing without the overlapping paths** (docs/90 5.12, F-129): given
//!   `skip` — only paths a land stopped on — the rest of `base..branch` lands
//!   ([`Step::LandedWithout`]); the worker's change to the skipped files stays
//!   on its branch (kept), named in the commit body, and the person's
//!   uncommitted files are never touched.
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
//! * **What the person saves while the check runs stays theirs** (F-236). The
//!   commit is made of the replayed change itself ([`Landed`]), never of the
//!   files as they are by then, and putting back takes the worker's change out
//!   from under a later edit, or leaves the file and names it.
//! * After a clean land the branch is deleted (`-D`: it is never merged as
//!   such), unless paths were skipped; the saved ref stays.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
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
    /// The person said to take it though its check did not pass (F-199): the
    /// check after the land does not take it back either.
    pub accepted: bool,
}

/// What happened to one item. The run stops at the first that is not
/// [`Step::Landed`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Landed { task_id: String, branch: String, saved: Option<String> },
    /// Landed without `skipped` (docs/90 5.12): the worker's change to those
    /// files is left on `branch`, which is kept.
    LandedWithout { task_id: String, branch: String, saved: Option<String>, skipped: Vec<String> },
    /// The change touches files the person holds uncommitted edits in
    /// (docs/90 5.12): nothing moved. The person commits or stashes theirs
    /// and the land runs again, or it runs again skipping `paths`.
    Overlap { task_id: String, paths: Vec<String> },
    Conflict { task_id: String, files: Vec<String> },
    /// `kept`: files edited while the check ran, left as they are with the
    /// worker's change still in them.
    CheckFailed { task_id: String, tail: String, kept: Vec<String> },
    Refused { task_id: String, why: String },
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = provider::env_path::background_git(dir, args).map_err(|e| e.to_string())?.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// `git <args>` with `input` on its stdin (bytes: a binary patch).
fn git_fed(dir: &Path, args: &[&str], input: &[u8]) -> Result<(), String> {
    git_fed_env(dir, args, input, &[])
}

fn git_fed_env(dir: &Path, args: &[&str], input: &[u8], env: &[(&str, &std::ffi::OsStr)]) -> Result<(), String> {
    let mut child = provider::env_path::background_git(dir, args).map_err(|e| e.to_string())?.envs(env.iter().copied()).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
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
    let out = provider::env_path::background_git(root, &["status", "--porcelain=v1", "-z", "--untracked-files=all", "--no-renames"]).map_err(|e| e.to_string())?.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).split('\0').filter(|e| e.len() > 3).map(|e| e[3..].to_owned()).collect())
}

/// A replayed change: the tree it made, and the commit it was made on.
struct Landed {
    tree: String,
    head: String,
}

impl Landed {
    /// What the replay just left in the index.
    fn read(root: &Path) -> Result<Self, String> {
        Ok(Self { tree: git(root, &["write-tree"])?, head: git(root, &["rev-parse", "HEAD"])? })
    }

    /// The `paths` a person (or the check) has changed on disk since.
    fn edited_since(&self, root: &Path, paths: &[String]) -> Result<Vec<String>, String> {
        let mut args = vec!["diff", "--name-only", "--no-renames", "-z", self.tree.as_str(), "--"];
        args.extend(paths.iter().map(String::as_str));
        let mut edited = nul_list(&git(root, &args)?);
        let gone = paths.iter().filter(|path| !edited.contains(path) && blob(root, &self.tree, path).is_none());
        let back = gone.filter(|path| root.join(path).symlink_metadata().is_ok()).cloned().collect::<Vec<_>>();
        edited.extend(back);
        Ok(edited)
    }

    /// Commit the replayed `paths` as the replay left them, on an index of
    /// its own, so neither the files nor what is staged by now goes in.
    fn commit(&self, root: &Path, paths: &[String], message: &str) -> Result<(), String> {
        let mut since = vec!["diff", "--name-only", "--no-renames", "-z", self.head.as_str(), "HEAD", "--"];
        since.extend(paths.iter().map(String::as_str));
        let committed = nul_list(&git(root, &since)?);
        if !committed.is_empty() {
            return Err(format!("{} changed on the branch while the check ran", committed.join(", ")));
        }
        let index = std::env::temp_dir().join(format!("baaz-land-index-{}-{}", std::process::id(), self.tree));
        let done = self.commit_on(root, &index, paths, message);
        let _ = std::fs::remove_file(&index);
        done?;
        let mut args = vec!["reset", "-q", "HEAD", "--"];
        args.extend(paths.iter().map(String::as_str));
        let _ = git(root, &args);
        Ok(())
    }

    fn commit_on(&self, root: &Path, index: &Path, paths: &[String], message: &str) -> Result<(), String> {
        let run = |args: &[&str], input: &[u8]| git_fed_env(root, args, input, &[("GIT_INDEX_FILE", index.as_os_str())]);
        run(&["read-tree", "HEAD"], b"")?;
        let mut entries = String::new();
        for path in paths {
            let entry = git(root, &["ls-tree", "-z", self.tree.as_str(), "--", path])?;
            match entry.trim_end_matches('\0') {
                "" => entries.push_str(&format!("0 {}\t{path}\0", "0".repeat(self.tree.len()))),
                entry => entries.push_str(&format!("{entry}\0")),
            }
        }
        run(&["update-index", "-z", "--index-info"], entries.as_bytes())?;
        run(&["-c", "user.name=Baaz", "-c", "user.email=baaz@localhost", "commit", "-q", "--no-edit", "-m", message], b"")
    }
}

/// `path` as `commit` (or a tree) has it.
fn blob(root: &Path, commit: &str, path: &str) -> Option<Vec<u8>> {
    let out = provider::env_path::tool("git").current_dir(root).args(["cat-file", "blob", &format!("{commit}:{path}")]).output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// `now`, with what `landed` did to `before` taken out and everything since
/// left in; `None` when the two overlap.
fn without_change(now: &Path, landed: &[u8], before: &[u8]) -> Option<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("baaz-land-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).ok()?;
    let (base, other) = (dir.join("landed"), dir.join("before"));
    let merged = (std::fs::write(&base, landed).is_ok() && std::fs::write(&other, before).is_ok())
        .then(|| provider::env_path::tool("git").args(["merge-file", "-p"]).args([now, &base, &other]).output().ok())
        .flatten();
    let _ = std::fs::remove_dir_all(&dir);
    merged.filter(|out| out.status.success()).map(|out| out.stdout)
}

/// Put `paths` back as `HEAD` has them (index and files), removing the ones
/// that did not exist before the replay (`existed`). Only ever called on
/// paths that held no uncommitted work when the replay began; those edited
/// after it (`landed`, once it applied) keep the edit and lose only the
/// replayed change, or stay as they are and are returned.
fn put_back(root: &Path, paths: &[String], existed: &[bool], landed: Option<&Landed>) -> Vec<String> {
    let edited = match landed {
        Some(landed) => landed.edited_since(root, paths).unwrap_or_else(|_| paths.to_vec()),
        None => Vec::new(),
    };
    let mut args = vec!["reset", "-q", "HEAD", "--"];
    args.extend(paths.iter().map(String::as_str));
    let _ = git(root, &args);
    let mut kept = Vec::new();
    for (path, existed) in paths.iter().zip(existed) {
        let file = root.join(path);
        if let Some(landed) = landed.filter(|_| edited.contains(path)) {
            let plain = file.symlink_metadata().is_ok_and(|meta| meta.is_file());
            let blobs = blob(root, &landed.tree, path).zip(blob(root, &landed.head, path)).filter(|_| plain);
            match blobs.and_then(|(after, before)| without_change(&file, &after, &before)) {
                Some(text) if std::fs::write(&file, &text).is_ok() => {}
                _ => kept.push(path.clone()),
            }
            continue;
        }
        let in_head = git(root, &["cat-file", "-e", &format!("HEAD:{path}")]).is_ok();
        if in_head {
            let _ = git(root, &["checkout", "-q", "HEAD", "--", path]);
        } else if !existed {
            let _ = std::fs::remove_file(file);
        }
    }
    kept
}

/// An item's change: its branch tip, its base and the paths `base..tip`
/// touches, or why it cannot be read.
fn change_of(root: &Path, item: &Item) -> Result<(String, String, Vec<String>), String> {
    let tip = git(root, &["rev-parse", "--verify", &format!("{}^{{commit}}", item.branch)]).map_err(|_| format!("its branch {} is gone", item.branch))?;
    let base = match item.base.clone().filter(|b| !b.is_empty()) {
        Some(base) => base,
        None => git(root, &["merge-base", "HEAD", &tip]).map_err(|why| format!("its branch shares no history with this folder: {why}"))?,
    };
    let paths = git(root, &["diff", "--name-only", "--no-renames", "-z", &base, &tip]).map(|s| nul_list(&s)).unwrap_or_default();
    if paths.is_empty() {
        return Err("its branch changes nothing since it started".into());
    }
    Ok((tip, base, paths))
}

/// Which of `paths` hold the person's uncommitted work (`dirty`).
fn overlap(paths: &[String], dirty: &[String]) -> Vec<String> {
    paths.iter().filter(|p| dirty.iter().any(|d| d == *p || d.strip_suffix('/').is_some_and(|dir| p.starts_with(&format!("{dir}/"))))).cloned().collect()
}

/// Land `items` into `root`'s checked-out branch (blocking).
pub fn land(state_dir: &Path, root: &Path, items: &[Item], check: &Check, deadline: Duration) -> Vec<Step> {
    land_skipping(state_dir, root, items, &[], check, deadline)
}

/// [`land`], leaving out `skip` (docs/90 5.12): only paths a land stops on
/// with [`Step::Overlap`] — a path in `skip` that is not one of this run's
/// overlapping paths refuses the whole run before anything moves.
pub fn land_skipping(state_dir: &Path, root: &Path, items: &[Item], skip: &[String], check: &Check, deadline: Duration) -> Vec<Step> {
    let mut out = Vec::new();
    let root: PathBuf = git(root, &["rev-parse", "--show-toplevel"]).map(PathBuf::from).unwrap_or_else(|_| root.to_path_buf());
    let root = root.as_path();
    if !skip.is_empty() {
        let first = items.first().map(|i| i.task_id.clone()).unwrap_or_default();
        let dirty = match dirty_paths(root) {
            Ok(dirty) => dirty,
            Err(why) => return vec![Step::Refused { task_id: first, why: format!("git could not read the folder's state: {why}") }],
        };
        let overlapping: Vec<String> = items.iter().filter_map(|item| change_of(root, item).ok()).flat_map(|(_, _, paths)| overlap(&paths, &dirty)).collect();
        let stray: Vec<&String> = skip.iter().filter(|p| !overlapping.contains(p)).collect();
        if !stray.is_empty() {
            let stray: Vec<&str> = stray.iter().map(|p| p.as_str()).collect();
            return vec![Step::Refused { task_id: first, why: format!("skip_paths takes only files a land stopped on because you have uncommitted edits there; not one: {}", stray.join(", ")) }];
        }
    }
    for item in items {
        let refused = |why: String| Step::Refused { task_id: item.task_id.clone(), why };
        let (tip, base, all) = match change_of(root, item) {
            Ok(change) => change,
            Err(why) => {
                out.push(refused(why));
                return out;
            }
        };
        let skipped: Vec<String> = all.iter().filter(|p| skip.contains(p)).cloned().collect();
        let paths: Vec<String> = all.iter().filter(|p| !skip.contains(p)).cloned().collect();
        if paths.is_empty() {
            out.push(refused(format!("everything it changed is skipped ({}); nothing to land", skipped.join(", "))));
            return out;
        }
        // The person's uncommitted work stays theirs: stop only when the
        // replay would touch it.
        let dirty = match dirty_paths(root) {
            Ok(dirty) => dirty,
            Err(why) => {
                out.push(refused(format!("git could not read the folder's state: {why}")));
                return out;
            }
        };
        let clash = overlap(&paths, &dirty);
        if !clash.is_empty() {
            out.push(Step::Overlap { task_id: item.task_id.clone(), paths: clash });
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
        let excluded: Vec<String> = skipped.iter().map(|p| format!(":(top,literal,exclude){p}")).collect();
        let mut diff = vec!["diff", "--binary", "--no-renames", "--full-index", base.as_str(), tip.as_str()];
        if !excluded.is_empty() {
            diff.extend(["--", ":/"]);
            diff.extend(excluded.iter().map(String::as_str));
        }
        let patch = match provider::env_path::background_git(root, &diff).and_then(|mut cmd| cmd.output()) {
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
            put_back(root, &paths, &existed, None);
            if files.is_empty() {
                out.push(refused(format!("git refused to apply its change: {why}")));
            } else {
                out.push(Step::Conflict { task_id: item.task_id.clone(), files });
            }
            return out;
        }
        let landed = match Landed::read(root) {
            Ok(landed) => landed,
            Err(why) => {
                put_back(root, &paths, &existed, None);
                out.push(refused(format!("git could not read what it applied: {why}")));
                return out;
            }
        };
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
        // The person's yes to work that did not pass covers this check too
        // (F-210): the same missing tool would refuse it again here.
        if !passed && !item.accepted {
            let kept = put_back(root, &paths, &existed, Some(&landed));
            out.push(Step::CheckFailed { task_id: item.task_id.clone(), tail, kept });
            return out;
        }
        let mut message = format!("Land {} (task {})", item.branch, item.task_id);
        if !skipped.is_empty() {
            message.push_str(&format!("\n\nLeft on {} (the person had uncommitted edits there): {}", item.branch, skipped.join(", ")));
        }
        if let Err(why) = landed.commit(root, &paths, &message) {
            let kept = put_back(root, &paths, &existed, Some(&landed));
            let left = if kept.is_empty() { String::new() } else { format!("; {} edited meanwhile, left with its change in", kept.join(", ")) };
            out.push(refused(format!("the change could not be committed: {why}{left}")));
            return out;
        }
        if skipped.is_empty() {
            let _ = git(root, &["branch", "-D", &item.branch]);
            out.push(Step::Landed { task_id: item.task_id.clone(), branch: item.branch.clone(), saved });
        } else {
            out.push(Step::LandedWithout { task_id: item.task_id.clone(), branch: item.branch.clone(), saved, skipped });
        }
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
        Item { task_id: id.into(), branch: branch.into(), base: None, worktree: None, accepted: false }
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
        assert!(matches!(&steps[0], Step::Overlap { paths, .. } if paths == &["a.txt".to_owned()]), "{steps:?}");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "dirty\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// F-236: an edit the person saves while the check runs. When the check
    /// fails the worker's change comes out from under it; when it passes the
    /// edit stays uncommitted and out of Baaz's commit. One on the very lines
    /// the worker changed is left as it is, and named.
    #[test]
    fn what_the_person_saves_while_the_check_runs_stays_theirs() {
        let dir = repo();
        let state = dir.join(".git").join("baaz-state");
        let lines = |first: &str, last: &str| format!("{first}\n2\n3\n4\n5\n6\n7\n8\n{last}\n");
        std::fs::write(dir.join("a.txt"), lines("1", "9")).unwrap();
        git(&dir, &["commit", "-qam", "lines"]).unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        let run = |id: &str, check: &str| {
            let name = format!("baaz/{id}");
            let check = Check::Command(check.into());
            land(&state, &dir, &[item(id, &name)], &check, Duration::from_secs(30))
        };
        let edit = "perl -pi -e 's/^9$/mine/' a.txt; echo 'a new file' > new.txt";

        branch(&dir, "baaz/f1", "a.txt", &lines("worker", "9"));
        let head = git(&dir, &["rev-parse", "HEAD"]).unwrap();
        let steps = run("f1", &format!("{edit}; false"));
        assert!(matches!(&steps[..], [Step::CheckFailed { kept, .. }] if kept.is_empty()), "{steps:?}");
        assert_eq!(read("a.txt"), lines("1", "mine"), "theirs stays, the worker's is out");
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]).unwrap(), head);
        assert_eq!(status(&dir), vec![" M a.txt".to_owned(), "?? new.txt".to_owned()]);

        git(&dir, &["checkout", "-q", "--", "a.txt"]).unwrap();
        let steps = run("f1", edit);
        assert!(matches!(&steps[..], [Step::Landed { .. }]), "{steps:?}");
        assert_eq!(git(&dir, &["show", "HEAD:a.txt"]).unwrap(), lines("worker", "9").trim(), "only the worker's change is committed");
        assert_eq!(read("a.txt"), lines("worker", "mine"));
        assert_eq!(status(&dir), vec![" M a.txt".to_owned(), "?? new.txt".to_owned()], "theirs is uncommitted");

        // The same line: left alone, and said.
        git(&dir, &["checkout", "-q", "--", "a.txt"]).unwrap();
        branch(&dir, "baaz/f2", "a.txt", &lines("again", "9"));
        let steps = run("f2", "perl -pi -e 's/^again$/again, mine/' a.txt; false");
        assert!(matches!(&steps[..], [Step::CheckFailed { kept, .. }] if kept == &["a.txt".to_owned()]), "{steps:?}");
        assert_eq!(read("a.txt"), lines("again, mine", "9"));

        // A file the worker added, and one it deleted, edited meanwhile.
        git(&dir, &["checkout", "-q", "--", "a.txt"]).unwrap();
        branch(&dir, "baaz/f3", "added.txt", "worker\n");
        let steps = run("f3", "echo mine >> added.txt; false");
        assert!(matches!(&steps[..], [Step::CheckFailed { kept, .. }] if kept == &["added.txt".to_owned()]), "{steps:?}");
        assert_eq!(read("added.txt"), "worker\nmine\n");
        std::fs::remove_file(dir.join("added.txt")).unwrap();
        git(&dir, &["checkout", "-q", "-b", "baaz/f4", "main"]).unwrap();
        git(&dir, &["rm", "-q", "a.txt"]).unwrap();
        git(&dir, &["commit", "-qm", "f4"]).unwrap();
        git(&dir, &["checkout", "-q", "main"]).unwrap();
        let steps = run("f4", "echo mine > a.txt");
        assert!(matches!(&steps[..], [Step::Landed { .. }]), "{steps:?}");
        assert!(git(&dir, &["cat-file", "-e", "HEAD:a.txt"]).is_err(), "the deletion landed");
        assert_eq!(read("a.txt"), "mine\n");

        // The branch itself moved: nothing of the person's commit is undone.
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        branch(&dir, "baaz/f5", "b.txt", "worker\n");
        let steps = run("f5", "echo mine > b.txt; git add b.txt; git commit -qm mine b.txt");
        assert!(matches!(&steps[..], [Step::Refused { why, .. }] if why.contains("b.txt")), "{steps:?}");
        assert_eq!(git(&dir, &["show", "HEAD:b.txt"]).unwrap(), "mine");
        assert_eq!(read("b.txt"), "mine\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn status(dir: &Path) -> Vec<String> {
        let out = std::process::Command::new("git").current_dir(dir).args(["status", "--porcelain", "--untracked-files=all"]).output().unwrap();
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

        let w1 = Item { task_id: "w1".into(), branch: "baaz/w1".into(), base: Some(lead.commit.clone()), worktree: None, accepted: false };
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
        let w2 = Item { task_id: "w2".into(), branch: "baaz/w2".into(), base: Some(lead.commit), worktree: None, accepted: false };
        let steps = land(&state, &dir, &[w2], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[0], Step::Overlap { paths, .. } if paths == &["a.txt".to_owned()]), "{steps:?}");
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]).unwrap(), head, "nothing committed");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "lead edit\n", "the lead's edit untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 5.12 (F-129): a worker that changed a file the person holds
    /// uncommitted edits in stops with the paths; landing again skipping
    /// exactly those lands the rest in one commit, names the skipped file,
    /// keeps the branch and never touches the person's file; a skip path
    /// that was not one of them is refused before anything moves.
    #[test]
    fn a_land_can_leave_out_the_files_the_person_is_editing() {
        let dir = repo();
        let state = dir.join(".git").join("baaz-state");
        std::fs::write(dir.join("style.css"), "base\n").unwrap();
        git(&dir, &["add", "-A"]).unwrap();
        git(&dir, &["commit", "-qm", "style"]).unwrap();
        std::fs::write(dir.join("style.css"), "base\nperson's perf work\n").unwrap();
        let lead = crate::worktrees::lead_state(&dir).unwrap();
        let before = git(&dir, &["rev-parse", "HEAD"]).unwrap();

        let wt = dir.with_extension("wt-skip");
        git(&dir, &["worktree", "add", "-q", "-b", "baaz/s1", wt.to_str().unwrap(), &lead.commit]).unwrap();
        std::fs::write(wt.join("style.css"), "base\nperson's perf work\nworker's notes style\n").unwrap();
        std::fs::write(wt.join("notes.ts"), "notes\n").unwrap();
        git(&wt, &["add", "-A"]).unwrap();
        git(&wt, &["-c", "user.name=W", "-c", "user.email=w@example.invalid", "commit", "-qm", "worker"]).unwrap();
        git(&dir, &["worktree", "remove", "--force", wt.to_str().unwrap()]).unwrap();
        let s1 = || Item { task_id: "s1".into(), branch: "baaz/s1".into(), base: Some(lead.commit.clone()), worktree: None, accepted: false };
        let person = std::fs::read(dir.join("style.css")).unwrap();

        let steps = land(&state, &dir, &[s1()], &Check::Parse, Duration::from_secs(30));
        assert_eq!(steps, vec![Step::Overlap { task_id: "s1".into(), paths: vec!["style.css".into()] }]);
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]).unwrap(), before, "nothing moved");

        let steps = land_skipping(&state, &dir, &[s1()], &["notes.ts".into()], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[..], [Step::Refused { why, .. }] if why.contains("notes.ts")), "a path that was not refused: {steps:?}");
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]).unwrap(), before, "nothing moved");

        let steps = land_skipping(&state, &dir, &[s1()], &["style.css".into()], &Check::Parse, Duration::from_secs(30));
        assert_eq!(steps, vec![Step::LandedWithout { task_id: "s1".into(), branch: "baaz/s1".into(), saved: None, skipped: vec!["style.css".into()] }]);
        assert_eq!(git(&dir, &["rev-parse", "HEAD~1"]).unwrap(), before, "one commit");
        assert_eq!(git(&dir, &["show", "--name-only", "--format=", "HEAD"]).unwrap(), "notes.ts", "the rest landed");
        assert!(git(&dir, &["log", "-1", "--format=%b"]).unwrap().contains("style.css"), "the skipped file is named in the commit body");
        assert_eq!(std::fs::read(dir.join("style.css")).unwrap(), person, "the person's file byte-identical");
        assert_eq!(status(&dir), vec![" M style.css".to_owned()], "and still only theirs, uncommitted");
        assert!(git(&dir, &["rev-parse", "--verify", "baaz/s1"]).is_ok(), "the branch keeps the skipped change");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
