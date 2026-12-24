//! `task_land` (idea 8; docs/90 5.1): replay finished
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
//! * **Landing without the overlapping paths**: given
//!   `skip` — only paths a land stopped on — the rest of `base..branch` lands
//!   ([`Step::LandedWithout`]); the worker's change to the skipped files stays
//!   on its branch (kept), named in the commit body, and the person's
//!   uncommitted files are never touched.
//! * Each branch's worktree is saved first ([`crate::worktrees::save`]:
//!   its uncommitted work, when it has any, to `refs/baaz/preserved/<task id>`
//!   — a clean one, ignored files aside, leaves no ref (docs/90 5.10) —
//!   without touching the folder), so nothing a worker did is lost whatever
//!   happens next. The folder goes only after the land's commit
//!   ([`crate::worktrees::archive`]), then the branch: a land that stops
//!   leaves the worktree as it was (plan 101 F2).
//! * **One land per folder at a time** (plan 101 F1): a land holds its
//!   folder's lock from its first read to its last write, taken before the
//!   check's lock, so a second land of the same folder waits for the first
//!   instead of putting files back under it. Putting back restores only a
//!   path that still holds what its own replay wrote, and after the commit
//!   any landed path whose file differs from `HEAD` is named
//!   (`left_modified`).
//! * The change is replayed through a patch file, never read into memory,
//!   so a change of any size lands (plan 101 F2).
//! * The check runs one at a time per project ([`crate::checks::one_at_a_time`]),
//!   with the done-checks of the same project's workers.
//! * The check runs on the replayed tree; only a passing check commits it. A
//!   conflict or a failing check puts the replayed paths back as they were
//!   (history is never rewritten) and stops, naming the conflicted files or
//!   the check's tail. Never resolved here.
//! * **What the person saves while the check runs stays theirs**. The
//!   commit is made of the replayed change itself (`Landed`), never of the
//!   files as they are by then, and putting back takes the worker's change out
//!   from under a later edit, or leaves the file and names it.
//! * After a clean land the branch is deleted (`-D`: it is never merged as
//!   such), unless paths were skipped; the saved ref stays.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::checks::Check;
use crate::git_ops::{self, WRITE_TIMEOUT};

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
    /// The commit the person said to take though its check did not pass:
    /// the check after the land does not take it back either, and a branch
    /// that has moved on since does not land.
    pub accepted: Option<String>,
}

/// What happened to one item. The run stops at the first that is not
/// [`Step::Landed`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// `left_modified`: landed paths whose file in the folder differs from
    /// the commit just made (an edit saved while the check ran, or anything
    /// that put a file back): named, never touched.
    Landed { task_id: String, branch: String, saved: Option<String>, left_modified: Vec<String> },
    /// Landed without `skipped` (docs/90 5.12): the worker's change to those
    /// files is left on `branch`, which is kept.
    LandedWithout { task_id: String, branch: String, saved: Option<String>, skipped: Vec<String>, left_modified: Vec<String> },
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

fn land_git(root: &Path, args: &[&str]) -> Result<String, String> {
    git_ops::run_git(root, args, WRITE_TIMEOUT).map(|text| text.trim().to_owned())
}

fn nul_list(text: &str) -> Vec<String> {
    text.split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect()
}

/// The paths the lead folder holds uncommitted work in: tracked changes,
/// staged or not, and untracked files (not ignored ones).
pub fn dirty_paths(root: &Path) -> Result<Vec<String>, String> {
    let out = git_ops::run_git_large(root, &["status", "--porcelain=v1", "-z", "--untracked-files=all", "--no-renames"], WRITE_TIMEOUT)?;
    Ok(out.split('\0').filter(|e| e.len() > 3).map(|e| e[3..].to_owned()).collect())
}

/// A replayed change: the tree it made, and the commit it was made on.
struct Landed {
    tree: String,
    head: String,
}

impl Landed {
    /// What the replay just left in the index.
    fn read(root: &Path) -> Result<Self, String> {
        Ok(Self { tree: land_git(root, &["write-tree"])?, head: land_git(root, &["rev-parse", "HEAD"])? })
    }

    /// The `paths` a person (or the check) has changed on disk since.
    fn edited_since(&self, root: &Path, paths: &[String]) -> Result<Vec<String>, String> {
        let mut args = vec!["diff", "--name-only", "--no-renames", "-z", self.tree.as_str(), "--"];
        args.extend(paths.iter().map(String::as_str));
        let mut edited = nul_list(&land_git(root, &args)?);
        let gone = paths.iter().filter(|path| !edited.contains(path) && land_git(root, &["cat-file", "-e", &format!("{}:{path}", self.tree)]).is_err());
        let back = gone.filter(|path| root.join(path).symlink_metadata().is_ok()).cloned().collect::<Vec<_>>();
        edited.extend(back);
        Ok(edited)
    }

    /// Commit the replayed `paths` as the replay left them, on an index of
    /// its own, so neither the files nor what is staged by now goes in.
    fn commit(&self, root: &Path, paths: &[String], message: &str) -> Result<(), String> {
        let mut since = vec!["diff", "--name-only", "--no-renames", "-z", self.head.as_str(), "HEAD", "--"];
        since.extend(paths.iter().map(String::as_str));
        let committed = nul_list(&land_git(root, &since)?);
        if !committed.is_empty() {
            return Err(format!("{} changed on the branch while the check ran", committed.join(", ")));
        }
        let index = std::env::temp_dir().join(format!("baaz-land-index-{}-{}", std::process::id(), self.tree));
        let done = self.commit_on(root, &index, paths, message);
        let _ = std::fs::remove_file(&index);
        done?;
        let mut args = vec!["reset", "-q", "HEAD", "--"];
        args.extend(paths.iter().map(String::as_str));
        let _ = land_git(root, &args);
        Ok(())
    }

    fn commit_on(&self, root: &Path, index: &Path, paths: &[String], message: &str) -> Result<(), String> {
        let run = |args: &[&str], input: &[u8]| git_ops::run_git_bytes(root, args, WRITE_TIMEOUT, Some(input), &[("GIT_INDEX_FILE", index.as_os_str())]).map(|_| ());
        run(&["read-tree", "HEAD"], b"")?;
        let mut entries = String::new();
        for path in paths {
            let entry = land_git(root, &["ls-tree", "-z", self.tree.as_str(), "--", path])?;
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
    git_ops::run_git_bytes(root, &["cat-file", "blob", &format!("{commit}:{path}")], WRITE_TIMEOUT, None, &[]).ok()
}

/// `now`, with what `landed` did to `before` taken out and everything since
/// left in; `None` when the two overlap.
fn without_change(now: &Path, landed: &[u8], before: &[u8]) -> Option<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("baaz-land-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).ok()?;
    let (base, other) = (dir.join("landed"), dir.join("before"));
    let merged = (std::fs::write(&base, landed).is_ok() && std::fs::write(&other, before).is_ok())
        .then(|| git_ops::merge_file(now, &base, &other))
        .flatten();
    let _ = std::fs::remove_dir_all(&dir);
    merged
}

/// A path as the index and the folder hold it: its staged entry (mode,
/// blob and stage) and its file's blob, `None` where there is none.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PathState {
    staged: Option<String>,
    file: Option<String>,
}

impl PathState {
    fn of(root: &Path, path: &str) -> Self {
        let staged = land_git(root, &["ls-files", "-s", "--", path]).ok().filter(|s| !s.is_empty());
        let file = root.join(path).symlink_metadata().ok().and_then(|_| land_git(root, &["hash-object", "--", path]).ok());
        Self { staged, file }
    }
}

/// Put `paths` back as `HEAD` has them (index and files), removing the ones
/// that did not exist before the replay (`existed`). Only ever called on
/// paths that held no uncommitted work when the replay began; those edited
/// after it (`landed`, once it applied) keep the edit and lose only the
/// replayed change, or stay as they are and are returned. Before the replay
/// applied (`landed` is `None`), a path is put back only when the replay
/// changed it (it differs from `before`, taken just before the replay):
/// anything else there that is not as `HEAD` has it is someone else's,
/// left as it is and returned (plan 101 F1).
fn put_back(root: &Path, paths: &[String], existed: &[bool], landed: Option<&Landed>, before: &[PathState]) -> Vec<String> {
    let edited = match landed {
        Some(landed) => landed.edited_since(root, paths).unwrap_or_else(|_| paths.to_vec()),
        None => Vec::new(),
    };
    let mut kept = Vec::new();
    let mine: Vec<&String> = match landed {
        Some(_) => paths.iter().collect(),
        None => paths
            .iter()
            .zip(before.iter().map(Some).chain(std::iter::repeat(None)))
            .filter(|(path, before)| {
                let wrote = before.is_none_or(|before| PathState::of(root, path) != *before);
                let as_head = land_git(root, &["diff", "--quiet", "HEAD", "--", path]).is_ok() && root.join(path).symlink_metadata().is_ok() == land_git(root, &["cat-file", "-e", &format!("HEAD:{path}")]).is_ok();
                if !wrote && !as_head {
                    kept.push((*path).clone());
                }
                wrote
            })
            .map(|(path, _)| path)
            .collect(),
    };
    if !mine.is_empty() {
        let mut args = vec!["reset", "-q", "HEAD", "--"];
        args.extend(mine.iter().map(|p| p.as_str()));
        if let Err(why) = land_git(root, &args) {
            crate::baaz_log!("land: the index of {} could not be put back ({why})", root.display());
        }
    }
    for (path, existed) in paths.iter().zip(existed) {
        if !mine.contains(&path) {
            continue;
        }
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
        let in_head = land_git(root, &["cat-file", "-e", &format!("HEAD:{path}")]).is_ok();
        if in_head {
            if let Err(why) = land_git(root, &["checkout", "-q", "HEAD", "--", path]) {
                crate::baaz_log!("land: {path} could not be put back ({why})");
                kept.push(path.clone());
            }
        } else if !existed {
            let _ = std::fs::remove_file(file);
        }
    }
    kept
}

/// The land's own patch file goes once it is applied, or refused.
fn remove_patch(file: &Path) {
    if let Err(why) = std::fs::remove_file(file) {
        crate::baaz_log!("land: {} stays ({why})", file.display());
    }
}

/// The end of a refusal that names what [`put_back`] left alone.
fn left_as_is(kept: &[String]) -> String {
    if kept.is_empty() { String::new() } else { format!("; {} changed meanwhile and was left as it is", kept.join(", ")) }
}

/// Whether a branch's work is in the lead's branch already.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Merged {
    /// Its tip is an ancestor of `HEAD` (a merge), or every path it changed
    /// reads in `HEAD` as at its tip (a squash, a copy by hand).
    Yes,
    /// It changed nothing since it began.
    Nothing,
    /// These paths differ from `HEAD`.
    Differs(Vec<String>),
}

/// Whether what `base..tip` changed is in `root`'s `HEAD` (blocking).
/// `base` `None`: where the two part. `Err`: git could not say.
pub fn merged(root: &Path, base: Option<&str>, tip: &str) -> Result<Merged, String> {
    let list = |args: &[&str]| git_ops::run_git_large(root, args, WRITE_TIMEOUT).map(|text| nul_list(&text));
    let base = match base.filter(|b| !b.is_empty()) {
        Some(base) => base.to_owned(),
        None => land_git(root, &["merge-base", "HEAD", tip])?,
    };
    let changed = list(&["diff", "--name-only", "--no-renames", "-z", &base, tip])?;
    if changed.is_empty() {
        return Ok(Merged::Nothing);
    }
    match land_git(root, &["merge-base", "--is-ancestor", tip, "HEAD"]) {
        Ok(_) => return Ok(Merged::Yes),
        Err(why) if git_ops::unanswered(&why) => return Err(why),
        Err(_) => {}
    }
    // Mode and content both: a path the branch deleted must be gone.
    let apart: std::collections::HashSet<String> = list(&["diff", "--name-only", "--no-renames", "-z", tip, "HEAD"])?.into_iter().collect();
    let differs: Vec<String> = changed.into_iter().filter(|path| apart.contains(path)).collect();
    Ok(if differs.is_empty() { Merged::Yes } else { Merged::Differs(differs) })
}

/// Why work the person took does not land once it is not what they took.
const MOVED_ON: &str = "it changed after the person said yes to it; land it again so they can look at it as it is now";

/// An item's change: its branch tip, its base and the paths `base..tip`
/// touches, or why it cannot be read.
fn change_of(root: &Path, item: &Item) -> Result<(String, String, Vec<String>), String> {
    let tip = land_git(root, &["rev-parse", "--verify", &format!("{}^{{commit}}", item.branch)]).map_err(|_| format!("its branch {} is gone", item.branch))?;
    if item.accepted.as_ref().is_some_and(|agreed| *agreed != tip) {
        return Err(MOVED_ON.into());
    }
    let base = match item.base.clone().filter(|b| !b.is_empty()) {
        Some(base) => base,
        None => land_git(root, &["merge-base", "HEAD", &tip]).map_err(|why| format!("its branch shares no history with this folder: {why}"))?,
    };
    let paths = nul_list(git_ops::run_git_large(root, &["diff", "--name-only", "--no-renames", "-z", &base, &tip], WRITE_TIMEOUT)?.trim());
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
    let root: PathBuf = land_git(root, &["rev-parse", "--show-toplevel"]).map(PathBuf::from).unwrap_or_else(|_| root.to_path_buf());
    // One land per folder (plan 101 F1): taken before the check's lock,
    // which a worker's own check takes alone, so the two never cross.
    let lock = land_lock(&root);
    let _held = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    land_locked(state_dir, &root, items, skip, check, deadline)
}

/// The lock every land of the folder `root` (its top level) holds.
fn land_lock(root: &Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let key = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    LOCKS.get_or_init(Default::default).lock().unwrap_or_else(PoisonError::into_inner).entry(key).or_default().clone()
}

/// The landed `paths` whose file in the folder differs from `HEAD` now.
fn left_modified(root: &Path, paths: &[String]) -> Vec<String> {
    let mut args = vec!["diff", "--name-only", "--no-renames", "-z", "HEAD", "--"];
    args.extend(paths.iter().map(String::as_str));
    let mut left = git_ops::run_git_large(root, &args, WRITE_TIMEOUT).map(|s| nul_list(&s)).unwrap_or_default();
    // A landed file that is gone from the folder but in `HEAD` (a delete
    // shows in the diff) or one that came back after the land deleted it.
    let back = paths.iter().filter(|p| !left.contains(p) && root.join(p).symlink_metadata().is_ok() && land_git(root, &["cat-file", "-e", &format!("HEAD:{p}")]).is_err());
    left.extend(back.cloned().collect::<Vec<_>>());
    left
}

fn land_locked(state_dir: &Path, root: &Path, items: &[Item], skip: &[String], check: &Check, deadline: Duration) -> Vec<Step> {
    let mut out = Vec::new();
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
        // Save the work before anything moves; the folder stays until the
        // commit (plan 101 F2).
        let saved = match &item.worktree {
            Some(worktree) => match crate::worktrees::save(worktree, &item.task_id) {
                Ok(saved) => saved,
                Err(why) => {
                    out.push(refused(format!("its worktree could not be saved: {why}")));
                    return out;
                }
            },
            None => None,
        };
        // The change goes through a file of its own: any size lands.
        let patch_file = std::env::temp_dir().join(format!("baaz-land-{}.patch", uuid::Uuid::new_v4()));
        let output = format!("--output={}", patch_file.display());
        let excluded: Vec<String> = skipped.iter().map(|p| format!(":(top,literal,exclude){p}")).collect();
        let mut diff = vec!["diff", "--binary", "--no-renames", "--full-index", output.as_str(), base.as_str(), tip.as_str()];
        if !excluded.is_empty() {
            diff.extend(["--", ":/"]);
            diff.extend(excluded.iter().map(String::as_str));
        }
        if let Err(why) = git_ops::run_git(root, &diff, WRITE_TIMEOUT) {
            remove_patch(&patch_file);
            out.push(refused(format!("git could not read its change: {why}")));
            return out;
        }
        let existed: Vec<bool> = paths.iter().map(|p| root.join(p).symlink_metadata().is_ok()).collect();
        let before: Vec<PathState> = paths.iter().map(|p| PathState::of(root, p)).collect();
        let patch_path = patch_file.to_string_lossy().into_owned();
        let applied = git_ops::run_git(root, &["apply", "--3way", "--index", "--whitespace=nowarn", patch_path.as_str()], WRITE_TIMEOUT);
        remove_patch(&patch_file);
        if let Err(why) = applied {
            let files: Vec<String> = land_git(root, &["diff", "--name-only", "-z", "--diff-filter=U"]).map(|s| nul_list(&s)).unwrap_or_default();
            let kept = put_back(root, &paths, &existed, None, &before);
            if files.is_empty() || !kept.is_empty() {
                let clash = if files.is_empty() { String::new() } else { format!(" (it conflicts in {})", files.join(", ")) };
                out.push(refused(format!("git refused to apply its change{clash}: {why}{}", left_as_is(&kept))));
            } else {
                out.push(Step::Conflict { task_id: item.task_id.clone(), files });
            }
            return out;
        }
        let landed = match Landed::read(root) {
            Ok(landed) => landed,
            Err(why) => {
                let kept = put_back(root, &paths, &existed, None, &before);
                out.push(refused(format!("git could not read what it applied: {why}{}", left_as_is(&kept))));
                return out;
            }
        };
        let (passed, tail) = match check {
            Check::Command(command) => {
                let env = crate::worktrees::env_for_folder(state_dir, root);
                let outcome = crate::checks::one_at_a_time(root, || crate::checks::run(root, command, deadline, &env));
                (outcome.passed, outcome.tail)
            }
            Check::Parse => match crate::checks::parse_files(root, &paths) {
                Ok(()) => (true, String::new()),
                Err(why) => (false, why),
            },
        };
        // The person's yes to work that did not pass covers this check too: the same missing tool would refuse it again here.
        if !passed && item.accepted.is_none() {
            let kept = put_back(root, &paths, &existed, Some(&landed), &before);
            out.push(Step::CheckFailed { task_id: item.task_id.clone(), tail, kept });
            return out;
        }
        let mut message = format!("Land {} (task {})", item.branch, item.task_id);
        if !skipped.is_empty() {
            message.push_str(&format!("\n\nLeft on {} (the person had uncommitted edits there): {}", item.branch, skipped.join(", ")));
        }
        if let Err(why) = landed.commit(root, &paths, &message) {
            let kept = put_back(root, &paths, &existed, Some(&landed), &before);
            let left = if kept.is_empty() { String::new() } else { format!("; {} edited meanwhile, left with its change in", kept.join(", ")) };
            out.push(refused(format!("the change could not be committed: {why}{left}")));
            return out;
        }
        // Committed: now the worktree's folder goes (its work is saved),
        // then the branch, which git keeps while a worktree has it out.
        if let Some(worktree) = &item.worktree {
            if let Err(why) = crate::worktrees::archive(state_dir, worktree, &item.task_id) {
                crate::baaz_log!("land: {} landed, but its worktree stays ({why})", item.task_id);
            }
        }
        // Whatever happened to the files meanwhile (an edit, the
        // worktree's own teardown), the land says so.
        let left_modified = left_modified(root, &paths);
        if skipped.is_empty() {
            let _ = land_git(root, &["branch", "-D", &item.branch]);
            out.push(Step::Landed { task_id: item.task_id.clone(), branch: item.branch.clone(), saved, left_modified });
        } else {
            out.push(Step::LandedWithout { task_id: item.task_id.clone(), branch: item.branch.clone(), saved, skipped, left_modified });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> std::path::PathBuf {
        // Not the clock: two tests in one tick shared a folder.
        let dir = std::env::temp_dir().join(format!("baaz-land-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        land_git(&dir, &["init", "-q", "-b", "main"]).unwrap();
        land_git(&dir, &["config", "user.email", "t@example.invalid"]).unwrap();
        land_git(&dir, &["config", "user.name", "T"]).unwrap();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        land_git(&dir, &["add", "-A"]).unwrap();
        land_git(&dir, &["commit", "-qm", "init"]).unwrap();
        dir
    }

    fn branch(dir: &Path, name: &str, file: &str, text: &str) {
        land_git(dir, &["checkout", "-q", "-b", name, "main"]).unwrap();
        std::fs::write(dir.join(file), text).unwrap();
        land_git(dir, &["add", "-A"]).unwrap();
        land_git(dir, &["commit", "-qm", name]).unwrap();
        land_git(dir, &["checkout", "-q", "main"]).unwrap();
    }

    fn item(id: &str, branch: &str) -> Item {
        Item { task_id: id.into(), branch: branch.into(), base: None, worktree: None, accepted: None }
    }

    ///  on a temp repository: two branches land one at a time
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
        assert!(land_git(&dir, &["rev-parse", "--verify", "baaz/t1"]).is_err(), "a landed branch is deleted");

        branch(&dir, "baaz/t3", "a.txt", "three\n");
        branch(&dir, "baaz/t4", "a.txt", "four\n");
        let head = land_git(&dir, &["rev-parse", "HEAD"]).unwrap();
        let steps = land(&state, &dir, &[item("t3", "baaz/t3"), item("t4", "baaz/t4")], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[0], Step::Landed { .. }));
        assert_eq!(steps[1], Step::Conflict { task_id: "t4".into(), files: vec!["a.txt".into()] });
        assert!(land_git(&dir, &["status", "--porcelain", "--untracked-files=no"]).unwrap().is_empty(), "the conflict was aborted, never resolved");
        assert_ne!(land_git(&dir, &["rev-parse", "HEAD"]).unwrap(), head);
        assert!(land_git(&dir, &["rev-parse", "--verify", "baaz/t4"]).is_ok(), "an unlanded branch stays");

        branch(&dir, "baaz/t5", "d.txt", "d\n");
        let before = land_git(&dir, &["rev-parse", "HEAD"]).unwrap();
        let steps = land(&state, &dir, &[item("t5", "baaz/t5")], &Check::Command("false".into()), Duration::from_secs(30));
        assert!(matches!(&steps[0], Step::CheckFailed { .. }));
        assert_eq!(land_git(&dir, &["rev-parse", "HEAD"]).unwrap(), before, "a failing check commits nothing");
        assert!(!dir.join("d.txt").exists());

        // docs/90 5.1: uncommitted work refuses a land only when the land
        // would touch it, and says which file.
        std::fs::write(dir.join("a.txt"), "dirty\n").unwrap();
        let steps = land(&state, &dir, &[item("t4", "baaz/t4")], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[0], Step::Overlap { paths, .. } if paths == &["a.txt".to_owned()]), "{steps:?}");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "dirty\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An edit the person saves while the check runs. When the check
    /// fails the worker's change comes out from under it; when it passes the
    /// edit stays uncommitted and out of Baaz's commit. One on the very lines
    /// the worker changed is left as it is, and named.
    #[test]
    fn what_the_person_saves_while_the_check_runs_stays_theirs() {
        let dir = repo();
        let state = dir.join(".git").join("baaz-state");
        let lines = |first: &str, last: &str| format!("{first}\n2\n3\n4\n5\n6\n7\n8\n{last}\n");
        std::fs::write(dir.join("a.txt"), lines("1", "9")).unwrap();
        land_git(&dir, &["commit", "-qam", "lines"]).unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        let run = |id: &str, check: &str| {
            let name = format!("baaz/{id}");
            let check = Check::Command(check.into());
            land(&state, &dir, &[item(id, &name)], &check, Duration::from_secs(30))
        };
        let edit = "perl -pi -e 's/^9$/mine/' a.txt; echo 'a new file' > new.txt";

        branch(&dir, "baaz/f1", "a.txt", &lines("worker", "9"));
        let head = land_git(&dir, &["rev-parse", "HEAD"]).unwrap();
        let steps = run("f1", &format!("{edit}; false"));
        assert!(matches!(&steps[..], [Step::CheckFailed { kept, .. }] if kept.is_empty()), "{steps:?}");
        assert_eq!(read("a.txt"), lines("1", "mine"), "theirs stays, the worker's is out");
        assert_eq!(land_git(&dir, &["rev-parse", "HEAD"]).unwrap(), head);
        assert_eq!(status(&dir), vec![" M a.txt".to_owned(), "?? new.txt".to_owned()]);

        land_git(&dir, &["checkout", "-q", "--", "a.txt"]).unwrap();
        let steps = run("f1", edit);
        assert!(matches!(&steps[..], [Step::Landed { .. }]), "{steps:?}");
        assert_eq!(land_git(&dir, &["show", "HEAD:a.txt"]).unwrap(), lines("worker", "9").trim(), "only the worker's change is committed");
        assert_eq!(read("a.txt"), lines("worker", "mine"));
        assert_eq!(status(&dir), vec![" M a.txt".to_owned(), "?? new.txt".to_owned()], "theirs is uncommitted");

        // The same line: left alone, and said.
        land_git(&dir, &["checkout", "-q", "--", "a.txt"]).unwrap();
        branch(&dir, "baaz/f2", "a.txt", &lines("again", "9"));
        let steps = run("f2", "perl -pi -e 's/^again$/again, mine/' a.txt; false");
        assert!(matches!(&steps[..], [Step::CheckFailed { kept, .. }] if kept == &["a.txt".to_owned()]), "{steps:?}");
        assert_eq!(read("a.txt"), lines("again, mine", "9"));

        // A file the worker added, and one it deleted, edited meanwhile.
        land_git(&dir, &["checkout", "-q", "--", "a.txt"]).unwrap();
        branch(&dir, "baaz/f3", "added.txt", "worker\n");
        let steps = run("f3", "echo mine >> added.txt; false");
        assert!(matches!(&steps[..], [Step::CheckFailed { kept, .. }] if kept == &["added.txt".to_owned()]), "{steps:?}");
        assert_eq!(read("added.txt"), "worker\nmine\n");
        std::fs::remove_file(dir.join("added.txt")).unwrap();
        land_git(&dir, &["checkout", "-q", "-b", "baaz/f4", "main"]).unwrap();
        land_git(&dir, &["rm", "-q", "a.txt"]).unwrap();
        land_git(&dir, &["commit", "-qm", "f4"]).unwrap();
        land_git(&dir, &["checkout", "-q", "main"]).unwrap();
        let steps = run("f4", "echo mine > a.txt");
        assert!(matches!(&steps[..], [Step::Landed { .. }]), "{steps:?}");
        assert!(land_git(&dir, &["cat-file", "-e", "HEAD:a.txt"]).is_err(), "the deletion landed");
        assert_eq!(read("a.txt"), "mine\n");

        // The branch itself moved: nothing of the person's commit is undone.
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        branch(&dir, "baaz/f5", "b.txt", "worker\n");
        let steps = run("f5", "echo mine > b.txt; git add b.txt; git commit -qm mine b.txt");
        assert!(matches!(&steps[..], [Step::Refused { why, .. }] if why.contains("b.txt")), "{steps:?}");
        assert_eq!(land_git(&dir, &["show", "HEAD:b.txt"]).unwrap(), "mine");
        assert_eq!(read("b.txt"), "mine\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn status(dir: &Path) -> Vec<String> {
        let out = std::process::Command::new("git").current_dir(dir).args(["status", "--porcelain", "--untracked-files=all"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect()
    }

    /// docs/90 5.1: a worker cut from a dirty lead's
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
        let before = land_git(&dir, &["rev-parse", "HEAD"]).unwrap();

        let wt = dir.with_extension("wt1");
        land_git(&dir, &["worktree", "add", "-q", "-b", "baaz/w1", wt.to_str().unwrap(), &lead.commit]).unwrap();
        assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "lead edit\n", "the worker sees the lead's edit");
        assert!(wt.join("u.txt").is_file(), "and its untracked file");
        std::fs::write(wt.join("c.txt"), "worker\n").unwrap();
        land_git(&wt, &["add", "-A"]).unwrap();
        land_git(&wt, &["-c", "user.name=W", "-c", "user.email=w@example.invalid", "commit", "-qm", "worker"]).unwrap();
        land_git(&dir, &["worktree", "remove", "--force", wt.to_str().unwrap()]).unwrap();

        let w1 = Item { task_id: "w1".into(), branch: "baaz/w1".into(), base: Some(lead.commit.clone()), worktree: None, accepted: None };
        let steps = land(&state, &dir, &[w1], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[0], Step::Landed { .. }), "{steps:?}");
        assert_eq!(land_git(&dir, &["rev-parse", "HEAD~1"]).unwrap(), before, "one commit");
        assert_eq!(land_git(&dir, &["show", "--name-only", "--format=", "HEAD"]).unwrap(), "c.txt", "only the worker's change landed");
        assert_eq!(status(&dir), vec![" M a.txt".to_owned(), "?? u.txt".to_owned()], "the lead's edit is still uncommitted, its file still untracked");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "lead edit\n");
        assert!(land_git(&dir, &["rev-parse", "--verify", "baaz/w1"]).is_err(), "the landed branch is deleted");

        // A worker that edits the lead's dirty file: refused, by name.
        let lead = crate::worktrees::lead_state(&dir).unwrap();
        let wt = dir.with_extension("wt2");
        land_git(&dir, &["worktree", "add", "-q", "-b", "baaz/w2", wt.to_str().unwrap(), &lead.commit]).unwrap();
        std::fs::write(wt.join("a.txt"), "worker edit\n").unwrap();
        land_git(&wt, &["-c", "user.name=W", "-c", "user.email=w@example.invalid", "commit", "-qam", "worker"]).unwrap();
        land_git(&dir, &["worktree", "remove", "--force", wt.to_str().unwrap()]).unwrap();
        let head = land_git(&dir, &["rev-parse", "HEAD"]).unwrap();
        let w2 = Item { task_id: "w2".into(), branch: "baaz/w2".into(), base: Some(lead.commit), worktree: None, accepted: None };
        let steps = land(&state, &dir, &[w2], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[0], Step::Overlap { paths, .. } if paths == &["a.txt".to_owned()]), "{steps:?}");
        assert_eq!(land_git(&dir, &["rev-parse", "HEAD"]).unwrap(), head, "nothing committed");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "lead edit\n", "the lead's edit untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 5.12: a worker that changed a file the person holds
    /// uncommitted edits in stops with the paths; landing again skipping
    /// exactly those lands the rest in one commit, names the skipped file,
    /// keeps the branch and never touches the person's file; a skip path
    /// that was not one of them is refused before anything moves.
    #[test]
    fn a_land_can_leave_out_the_files_the_person_is_editing() {
        let dir = repo();
        let state = dir.join(".git").join("baaz-state");
        std::fs::write(dir.join("style.css"), "base\n").unwrap();
        land_git(&dir, &["add", "-A"]).unwrap();
        land_git(&dir, &["commit", "-qm", "style"]).unwrap();
        std::fs::write(dir.join("style.css"), "base\nperson's perf work\n").unwrap();
        let lead = crate::worktrees::lead_state(&dir).unwrap();
        let before = land_git(&dir, &["rev-parse", "HEAD"]).unwrap();

        let wt = dir.with_extension("wt-skip");
        land_git(&dir, &["worktree", "add", "-q", "-b", "baaz/s1", wt.to_str().unwrap(), &lead.commit]).unwrap();
        std::fs::write(wt.join("style.css"), "base\nperson's perf work\nworker's notes style\n").unwrap();
        std::fs::write(wt.join("notes.ts"), "notes\n").unwrap();
        land_git(&wt, &["add", "-A"]).unwrap();
        land_git(&wt, &["-c", "user.name=W", "-c", "user.email=w@example.invalid", "commit", "-qm", "worker"]).unwrap();
        land_git(&dir, &["worktree", "remove", "--force", wt.to_str().unwrap()]).unwrap();
        let s1 = || Item { task_id: "s1".into(), branch: "baaz/s1".into(), base: Some(lead.commit.clone()), worktree: None, accepted: None };
        let person = std::fs::read(dir.join("style.css")).unwrap();

        let steps = land(&state, &dir, &[s1()], &Check::Parse, Duration::from_secs(30));
        assert_eq!(steps, vec![Step::Overlap { task_id: "s1".into(), paths: vec!["style.css".into()] }]);
        assert_eq!(land_git(&dir, &["rev-parse", "HEAD"]).unwrap(), before, "nothing moved");

        let steps = land_skipping(&state, &dir, &[s1()], &["notes.ts".into()], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[..], [Step::Refused { why, .. }] if why.contains("notes.ts")), "a path that was not refused: {steps:?}");
        assert_eq!(land_git(&dir, &["rev-parse", "HEAD"]).unwrap(), before, "nothing moved");

        let steps = land_skipping(&state, &dir, &[s1()], &["style.css".into()], &Check::Parse, Duration::from_secs(30));
        assert_eq!(steps, vec![Step::LandedWithout { task_id: "s1".into(), branch: "baaz/s1".into(), saved: None, skipped: vec!["style.css".into()], left_modified: vec![] }]);
        assert_eq!(land_git(&dir, &["rev-parse", "HEAD~1"]).unwrap(), before, "one commit");
        assert_eq!(land_git(&dir, &["show", "--name-only", "--format=", "HEAD"]).unwrap(), "notes.ts", "the rest landed");
        assert!(land_git(&dir, &["log", "-1", "--format=%b"]).unwrap().contains("style.css"), "the skipped file is named in the commit body");
        assert_eq!(std::fs::read(dir.join("style.css")).unwrap(), person, "the person's file byte-identical");
        assert_eq!(status(&dir), vec![" M style.css".to_owned()], "and still only theirs, uncommitted");
        assert!(land_git(&dir, &["rev-parse", "--verify", "baaz/s1"]).is_ok(), "the branch keeps the skipped change");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn random_file(dir: &Path, name: &str, len: usize, seed: u64) {
        let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let bytes: Vec<u8> = (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect();
        std::fs::write(dir.join(name), bytes).unwrap();
    }

    /// Plan 101 F1 (M3.5 L6): a second land of the same folder waits for
    /// the first instead of reading its staged change as the person's edit
    /// or putting files back under it. Land A's check blocks on a sentinel;
    /// land B of the same task must not return while it does. Released, A
    /// lands, B finds the branch gone, the folder is clean and the change
    /// is in `HEAD` once.
    #[test]
    fn a_second_land_of_one_root_waits_for_the_first() {
        let dir = repo();
        let state = dir.join(".git").join("baaz-state");
        branch(&dir, "baaz/fix", "check-guide.mjs", "fixed\n");
        let sentinel = dir.join(".git").join("release");
        let started = dir.join(".git").join("started");
        let check = Check::Command(format!("touch '{}'; while [ ! -f '{}' ]; do sleep 0.05; done", started.display(), sentinel.display()));
        let a = {
            let (state, dir, check) = (state.clone(), dir.clone(), check.clone());
            std::thread::spawn(move || land(&state, &dir, &[item("fix", "baaz/fix")], &check, Duration::from_secs(60)))
        };
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while !started.exists() && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(started.exists(), "land A reached its check");
        let (tx, rx) = std::sync::mpsc::channel();
        let b = {
            let (state, dir) = (state.clone(), dir.clone());
            std::thread::spawn(move || tx.send(land(&state, &dir, &[item("fix", "baaz/fix")], &Check::Parse, Duration::from_secs(60))).unwrap())
        };
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "land B waits while land A holds the folder");
        std::fs::write(&sentinel, "").unwrap();
        let first = a.join().unwrap();
        assert!(matches!(&first[..], [Step::Landed { left_modified, .. }] if left_modified.is_empty()), "{first:?}");
        let second = rx.recv_timeout(Duration::from_secs(30)).expect("land B answers once A is done");
        b.join().unwrap();
        assert!(matches!(&second[..], [Step::Refused { why, .. }] if why.contains("is gone")), "{second:?}");
        assert!(status(&dir).is_empty(), "the folder is clean: {:?}", status(&dir));
        assert_eq!(land_git(&dir, &["log", "--format=%s", "--", "check-guide.mjs"]).unwrap().lines().count(), 1, "the change is in HEAD once");
        assert_eq!(std::fs::read_to_string(dir.join("check-guide.mjs")).unwrap(), "fixed\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Plan 101 F1: before a replay applied, putting back restores only
    /// what that replay wrote. A change someone else staged in a path is
    /// left as it is, in the index and the file, and named.
    #[test]
    fn put_back_leaves_a_path_it_did_not_write() {
        let dir = repo();
        branch(&dir, "baaz/p", "a.txt", "the worker's\n");
        let tip = land_git(&dir, &["rev-parse", "baaz/p"]).unwrap();
        std::fs::write(dir.join("a.txt"), "another land's\n").unwrap();
        land_git(&dir, &["add", "a.txt"]).unwrap();
        // The replay that is putting back changed nothing here.
        let before = vec![PathState::of(&dir, "a.txt")];
        let kept = put_back(&dir, &["a.txt".to_owned()], &[true], None, &before);
        assert_eq!(kept, vec!["a.txt".to_owned()], "named, not put back");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "another land's\n", "the file is untouched");
        assert_eq!(status(&dir), vec!["M  a.txt".to_owned()], "and so is the index");
        // What this replay wrote itself does go back.
        land_git(&dir, &["reset", "-q", "--hard"]).unwrap();
        let before = vec![PathState::of(&dir, "a.txt")];
        land_git(&dir, &["checkout", &tip, "--", "a.txt"]).unwrap();
        assert!(put_back(&dir, &["a.txt".to_owned()], &[true], None, &before).is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
        assert!(status(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Plan 101 F2 (M3.5 L12): a change of 300 binary files, over git's
    /// read limit as a patch, lands.
    #[test]
    fn a_change_of_300_binary_files_lands() {
        let dir = repo();
        let state = dir.join(".git").join("baaz-state");
        land_git(&dir, &["checkout", "-q", "-b", "baaz/shots", "main"]).unwrap();
        std::fs::create_dir_all(dir.join("baseline")).unwrap();
        for n in 0..300 {
            random_file(&dir, &format!("baseline/{n:03}.png"), 20_000, n);
        }
        land_git(&dir, &["add", "-A"]).unwrap();
        land_git(&dir, &["commit", "-qm", "300 baselines"]).unwrap();
        land_git(&dir, &["checkout", "-q", "main"]).unwrap();
        let steps = land(&state, &dir, &[item("shots", "baaz/shots")], &Check::Parse, Duration::from_secs(120));
        assert!(matches!(&steps[..], [Step::Landed { left_modified, .. }] if left_modified.is_empty()), "{steps:?}");
        assert_eq!(land_git(&dir, &["show", "--name-only", "--format=", "HEAD"]).unwrap().lines().count(), 300);
        assert!(status(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Plan 101 F2: a land that stops (here on a conflict) leaves the
    /// worker's worktree where it was; its work is saved before anything
    /// moves, and the folder goes only after a commit.
    #[test]
    fn a_refused_land_keeps_the_worktree() {
        let dir = repo();
        let state = dir.join(".git").join("baaz-state");
        let spec = crate::worktrees::CreateSpec { state_dir: &state, project_root: &dir, project_id: None, branch_prefix: "baaz/", name: Some("task-k"), base: None };
        let worktree = crate::worktrees::create(&spec).expect("a worktree");
        std::fs::write(worktree.path.join("a.txt"), "theirs\n").unwrap();
        land_git(&worktree.path, &["-c", "user.name=W", "-c", "user.email=w@example.invalid", "commit", "-qam", "theirs"]).unwrap();
        std::fs::write(worktree.path.join("draft.txt"), "uncommitted\n").unwrap();
        std::fs::write(dir.join("a.txt"), "ours\n").unwrap();
        land_git(&dir, &["commit", "-qam", "ours"]).unwrap();
        let k = Item { task_id: "k".into(), branch: worktree.branch.clone(), base: Some(worktree.base.clone()), worktree: Some(worktree.clone()), accepted: None };
        let steps = land(&state, &dir, &[k], &Check::Parse, Duration::from_secs(30));
        assert!(matches!(&steps[..], [Step::Conflict { .. }]), "{steps:?}");
        assert!(worktree.path.join("draft.txt").is_file(), "the worktree and its uncommitted work stay");
        assert!(land_git(&dir, &["rev-parse", "--verify", &worktree.branch]).is_ok(), "and its branch");
        crate::db::close(crate::db::path_in(&state));
        let _ = std::fs::remove_dir_all(&worktree.path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Plan 101 F8: a squash and a real merge both read as merged; work
    /// that is not all there names the paths; a branch that did nothing is
    /// no merge; a deletion counts only when the path is gone.
    #[test]
    fn work_merged_by_hand_is_told_from_work_that_is_not() {
        let dir = repo();
        let start = land_git(&dir, &["rev-parse", "HEAD"]).unwrap();
        branch(&dir, "squashed", "b.txt", "b\n");
        branch(&dir, "real", "c.txt", "c\n");
        branch(&dir, "apart", "d.txt", "d\n");
        land_git(&dir, &["checkout", "-q", "-b", "drops", "main"]).unwrap();
        land_git(&dir, &["rm", "-q", "a.txt"]).unwrap();
        land_git(&dir, &["commit", "-qm", "drops a"]).unwrap();
        land_git(&dir, &["checkout", "-q", "main"]).unwrap();
        land_git(&dir, &["merge", "-q", "--squash", "squashed"]).unwrap();
        land_git(&dir, &["commit", "-qm", "by hand"]).unwrap();
        land_git(&dir, &["merge", "-q", "--no-ff", "--no-edit", "real"]).unwrap();
        let is = |name: &str| merged(&dir, Some(&start), name).unwrap();
        assert_eq!((is("squashed"), is("real")), (Merged::Yes, Merged::Yes));
        assert_eq!(is("apart"), Merged::Differs(vec!["d.txt".into()]));
        assert_eq!(is("drops"), Merged::Differs(vec!["a.txt".into()]));
        assert_eq!(merged(&dir, None, "main").unwrap(), Merged::Nothing);
        assert!(merged(&dir, Some(&start), "no-such-branch").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
