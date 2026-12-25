//! A worktree per session (design input).
//!
//! A session that opts in runs in its own `git worktree`, made under
//! `<worktrees root>/<project>/<name>` ([`worktrees_root`]) on a new branch `<prefix><name>`
//! (prefix from Settings, [`DEFAULT_BRANCH_PREFIX`] by default), cut from
//! the branch the project folder is on, or the `base_branch` it declares
//! ([`resolve_base`]). Its row in
//! `baaz.db` ([`crate::db::worktrees`]) holds the folder, the branch, the
//! commit it was cut from and its block of ten ports; the session row's
//! `worktree_id` ties the two once the session has an id.
//!
//! * **A writer's worktree** (docs/90 5.1) is cut instead from its lead's
//!   [`lead_state`]: the lead folder's `HEAD` plus a snapshot commit of its
//!   uncommitted work, never `origin`.
//! * **Made with `git worktree add -b`**, never `-B`: an existing branch of
//!   that name is an error, not a reset. Then locked, so `git worktree
//!   prune` never drops it while its folder is away.
//! * **`.worktreeinclude`** (gitignore syntax; the file Claude Code and Codex
//!   read): the untracked, ignored files it matches are copied from the
//!   project root, keeping their paths. No file, nothing copied. The
//!   project's own `copy` adds patterns to it, and `link` names ignored
//!   paths every worktree gets a link to (plan 101 F11; `give_declared`).
//! * **`.baaz/project.toml`** declares `setup`, `run` and `preview_url`
//!   ([`ProjectConfig`], read with `.baaz/local.toml` by [`crate::project`]). `run` and `preview_url` are the session's Run
//!   (in the app). `setup` runs once per worktree, in it, through
//!   `sh -c`, in its own session and process group (the `posix_spawn`
//!   helper, never `pre_exec`), with a timeout and its output in a log file
//!   beside the worktree ([`run_setup_once`]). A failing setup keeps the
//!   worktree.
//! * **Env**: [`Worktree::env`] — `BAAZ_WORKTREE_PATH`, `BAAZ_PROJECT_ROOT`,
//!   `BAAZ_PORT` (the first of the block), `BAAZ_PORT_COUNT`,
//!   `BAAZ_WORKTREE_ID` and `BAAZ_SLOT`; [`Worktree::full_env`] adds the
//!   project's `[env]`, expanded with them. The project folder itself gets
//!   no `BAAZ_WORKTREE_ID` and no `[env]`. A session
//!   that runs in no worktree gets a block for the life of its Run's
//!   terminal tab instead ([`run_port_block`], [`plain_env`]), taken from
//!   the top of the range down, so it never meets a worktree's row.
//! * **An unused worktree goes** ([`discard_unused`]): `git worktree remove`
//!   without `--force`, so a worktree with changes in it stays.
//! * **Archive and unarchive**: [`archive`]
//!   preserves the work (when it has any: a clean folder, ignored files
//!   aside, keeps only its head) to `refs/baaz/preserved/<session uuid>`
//!   through a temporary index ([`preserve`], on [`crate::checkpoints::write_tree`]),
//!   records the ref and the branch head on the row, then removes the
//!   folder (the branch stays); [`restore`] adds it back and puts the work
//!   back unstaged. [`move_back`] hands the worktree's changes to the
//!   project root instead.
//!
//! Every function here blocks on git: callers run it off the UI thread.
//! No gpui.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::git_ops::{spawn, Finished};

/// The branch prefix when Settings names none.
pub const DEFAULT_BRANCH_PREFIX: &str = "baaz/";
/// The first port Baaz hands a worktree.
pub const PORT_BASE: u16 = 41000;
/// Ports per worktree: `BAAZ_PORT` .. `BAAZ_PORT + PORT_BLOCK - 1`.
pub const PORT_BLOCK: u16 = 10;
/// How many blocks there are (41000–60999).
pub const PORT_BLOCKS: u16 = 2000;
/// How long a setup script may run before its group is killed.
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(600);
/// The file that names the ignored files a worktree gets copies of.
pub const INCLUDE_FILE: &str = ".worktreeinclude";
/// The project's own declarations, relative to its root.
pub use crate::project::PROJECT_FILE;
/// The folder under the state dir that holds every worktree.
const WORKTREES_DIR: &str = "worktrees";
/// How long a git command that is not a fetch or a setup may take.
const GIT_TIMEOUT: Duration = Duration::from_secs(60);

/// One worktree Baaz made, as its row holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    /// The row's id (a uuid).
    pub id: String,
    /// The project it was made for, when the session had one.
    pub project_id: Option<String>,
    /// The project's root: the main working tree it was added to.
    pub project_root: PathBuf,
    /// Its folder: the session's folder.
    pub path: PathBuf,
    /// The folder's last component (`s-1a2b3c`).
    pub name: String,
    /// The branch it is on.
    pub branch: String,
    /// The commit it was cut from.
    pub base: String,
    /// The first of its [`PORT_BLOCK`] ports.
    pub port: u16,
    /// The bare id of the session it was made for, once known.
    pub created_by_session: Option<String>,
    /// Set while it is archived: its folder is gone and this is what
    /// [`restore`] brings back.
    pub snapshot: Option<Snapshot>,
}

/// What an archived worktree left behind: the commit its branch was on and
/// the hidden ref holding its uncommitted and untracked work ([`preserve`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// `refs/baaz/preserved/<key>`, a commit whose tree is the worktree's
    /// files as they were (ignored files aside) and whose parent is
    /// [`Self::head`]. `None` when the folder was already gone or held
    /// nothing git keeps beyond its head (clean, ignored files aside), so
    /// there was nothing to keep but the branch.
    pub reference: Option<String>,
    /// The commit the worktree's branch was on.
    pub head: String,
}

impl Worktree {
    /// What the worktree's setup script (and anything else started for its
    /// session) is given on top of the inherited environment.
    /// `BAAZ_WORKTREE_ID` and `BAAZ_SLOT` (plan 100 §5.1) name what is the
    /// worktree's own outside its folder: a database, a key prefix.
    pub fn env(&self) -> Vec<(String, String)> {
        vec![
            ("BAAZ_WORKTREE_PATH".to_owned(), self.path.to_string_lossy().into_owned()),
            ("BAAZ_PROJECT_ROOT".to_owned(), self.project_root.to_string_lossy().into_owned()),
            ("BAAZ_PORT".to_owned(), self.port.to_string()),
            ("BAAZ_PORT_COUNT".to_owned(), PORT_BLOCK.to_string()),
            ("BAAZ_WORKTREE_ID".to_owned(), self.worktree_id()),
            ("BAAZ_SLOT".to_owned(), (self.port.saturating_sub(PORT_BASE) / PORT_BLOCK).to_string()),
        ]
    }

    /// `w` and the first ten hex digits of the row's id: lower case,
    /// `[a-z0-9]`, eleven characters, so a valid part of a database name, a
    /// key prefix or a host label. Never reused, unlike the port block.
    pub fn worktree_id(&self) -> String {
        let hex: String = self.id.chars().filter(char::is_ascii_hexdigit).map(|c| c.to_ascii_lowercase()).take(10).collect();
        format!("w{hex}")
    }

    /// [`Self::env`] and the project's `[env]` expanded with it
    /// ([`crate::project::expand_env`]): what everything started in the
    /// worktree gets — its session, terminals, setup and checks. Reads the
    /// project's files; blocks.
    pub fn full_env(&self) -> Vec<(String, String)> {
        let ours = self.env();
        let declared = crate::project::read(&self.path, &self.project_root).env;
        let mut env = crate::project::expand_env(&declared, &ours);
        env.extend(ours);
        env
    }

    /// Where its setup script's output goes: beside the folder, never in it.
    pub fn setup_log(&self) -> PathBuf {
        self.path.with_file_name(format!("{}.setup.log", self.name))
    }
}

/// Every worktree Baaz makes lives under here: `<state>/worktrees`, or for
/// a state folder under "Application Support" `~/Library/Baaz/<its
/// name>/worktrees`. No space in it: Claude Code asked
/// before every `ls` of such a folder, and links into it are not markdown.
/// No dot folder either, which file watchers skip.
pub fn worktrees_root(state_dir: &Path) -> PathBuf {
    let support = state_dir.parent().filter(|parent| parent.file_name().is_some_and(|name| name == "Application Support"));
    match (support.and_then(Path::parent), state_dir.file_name()) {
        (Some(library), Some(name)) => library.join("Baaz").join(name).join(WORKTREES_DIR),
        _ => state_dir.join(WORKTREES_DIR),
    }
}

/// Whether the folder is below the current worktree root.
pub fn is_worktree_folder(state_dir: &Path, folder: &Path) -> bool {
    let root = worktrees_root(state_dir);
    folder != root && folder.starts_with(root)
}

/// Whether `folder` lies in a git repository: it or an ancestor holds a
/// `.git` (a directory, or a worktree's file). A few `stat`s, no git: what
/// the new-session row checks before offering "Own worktree"; [`create`] still asks git itself.
pub fn in_git_repository(folder: &Path) -> bool {
    folder.ancestors().any(|dir| dir.join(".git").exists())
}

/// A short lowercase ascii slug of `text`: what a project folder's name
/// becomes when the project has no id.
fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() { "project".to_owned() } else { out.chars().take(40).collect() }
}

/// The folder a project's worktrees go in, under [`worktrees_root`].
fn project_folder(project_id: Option<&str>, root: &Path) -> String {
    match project_id.filter(|id| !id.trim().is_empty()) {
        Some(id) => slug(id),
        None => slug(&root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()),
    }
}

/// A fresh worktree name: `s-` and six hex digits.
fn fresh_name() -> String {
    let hex = uuid::Uuid::new_v4().simple().to_string();
    format!("s-{}", &hex[..6])
}

// ------------------------------------------------------------ git helpers

fn git(root: &Path, args: &[&str], timeout: Duration) -> Option<Finished> {
    spawn("git", root, args, None, true).and_then(|job| job.finish(Instant::now() + timeout))
}

fn git_ok(root: &Path, args: &[&str]) -> Result<String, String> {
    match git(root, args, GIT_TIMEOUT) {
        Some(done) if done.ok => Ok(done.text.trim().to_owned()),
        Some(done) => Err(first_line(&done.text, &format!("git {} failed", args.first().copied().unwrap_or("")))),
        None => Err(format!("git {} did not finish", args.first().copied().unwrap_or(""))),
    }
}

/// A rollback or clean-up step that failed. Nothing on screen depends on
/// it, but it leaves something behind (a lock, a stale entry in git's list,
/// a branch, a row), so the log names the step, the worktree and the error.
fn cleanup_failed(what: &str, path: &Path, error: &dyn std::fmt::Display) -> String {
    format!("worktree: {what} for {} failed: {error}", path.display())
}

/// Log `result` through [`cleanup_failed`] when it is an error.
fn logged<T, E: std::fmt::Display>(what: &str, path: &Path, result: Result<T, E>) {
    if let Err(error) = result {
        crate::baaz_log!("{}", cleanup_failed(what, path, &error));
    }
}

/// [`logged`] for a database step, which may also find no database.
fn logged_db<T, E: std::fmt::Display>(what: &str, path: &Path, result: Option<Result<T, E>>) {
    match result {
        Some(result) => logged(what, path, result),
        None => crate::baaz_log!("{}", cleanup_failed(what, path, &"Baaz's database is not available")),
    }
}

fn first_line(text: &str, fallback: &str) -> String {
    text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or(fallback).to_owned()
}

/// What a worktree is cut from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Base {
    /// The commit.
    pub commit: String,
    /// What it was read from: the project folder's branch, `HEAD` when it is
    /// on none, or `checkpoint`.
    pub label: String,
}

/// How long a declared base branch's fetch may take before the cached ref
/// is used.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// [`resolve_base`] for a declared `base_branch`: `None` when no local
/// branch has that name.
fn declared_base(root: &Path, branch: &str) -> Option<Base> {
    let local = git_ok(root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}^{{commit}}")]).ok()?;
    let upstream = git_ok(root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", &format!("{branch}@{{upstream}}")]).ok();
    let Some((remote, remote_branch)) = upstream.as_deref().and_then(|name| name.split_once('/')) else {
        return Some(Base { commit: local, label: branch.to_owned() });
    };
    match git(root, &["fetch", "--no-tags", "--quiet", remote, remote_branch], FETCH_TIMEOUT) {
        Some(done) if done.ok => {}
        Some(done) => crate::baaz_log!("worktree: fetching {remote}/{remote_branch} failed ({}); using the cached ref", first_line(&done.text, "no reason given")),
        None => crate::baaz_log!("worktree: fetching {remote}/{remote_branch} took over {}s; using the cached ref", FETCH_TIMEOUT.as_secs()),
    }
    let label = format!("{remote}/{remote_branch}");
    let fetched = git_ok(root, &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/{label}^{{commit}}")]).ok();
    match fetched {
        Some(fetched) if fetched != local && git_ok(root, &["merge-base", "--is-ancestor", &local, &fetched]).is_ok() => Some(Base { commit: fetched, label }),
        _ => Some(Base { commit: local, label: branch.to_owned() }),
    }
}

/// The commit a new worktree is cut from: the branch the project folder
/// is on, as it stands locally, or its `HEAD` when it is on no branch.
///
/// Not the remote's default branch, as it was until 21 Dec 2026: the owner
/// worked on `tenx` in a folder whose remote default was `main`, so a new
/// worktree held `main`'s code while [`lend_dependencies`] gave it `tenx`'s
/// installed packages, and the project's setup failed on a package `main`
/// still needs. A worktree is a second desk for the work in front of the
/// person. Uncommitted work is not carried (a writer's worktree carries it:
/// [`lead_state`]), and nothing is fetched.
///
/// A `base_branch` the project declares (plan 100 §6, either file) wins when
/// that branch exists here: its upstream is fetched first (that branch only,
/// within [`FETCH_TIMEOUT`]; a fetch that fails or times out uses the cached
/// ref, and says so in the log), and the newer of the two is taken — the
/// upstream when the local branch is behind it, else the local branch (the
/// person's latest work, not pushed yet: docs/90 5.8).
pub fn resolve_base(root: &Path) -> Result<Base, String> {
    if let Some(branch) = crate::project::read(root, root).base_branch {
        match declared_base(root, &branch) {
            Some(base) => return Ok(base),
            None => crate::baaz_log!("worktree: base_branch `{branch}` is not a branch here; cutting from the folder's branch"),
        }
    }
    let commit = git_ok(root, &["rev-parse", "--verify", "HEAD^{commit}"])
        .map_err(|_| "The project has no commit to start a worktree from.".to_owned())?;
    let label = git_ok(root, &["symbolic-ref", "--short", "-q", "HEAD"])
        .ok()
        .filter(|branch| !branch.is_empty())
        .unwrap_or_else(|| "HEAD".to_owned());
    Ok(Base { commit, label })
}

// ------------------------------------------------------ the lead's state

/// An untracked file larger than this is not carried into a writer's
/// worktree (docs/90 5.1).
pub const CARRY_FILE_LIMIT: u64 = 1024 * 1024;
/// The untracked files carried into a writer's worktree, in all.
pub const CARRY_TOTAL_LIMIT: u64 = 20 * 1024 * 1024;

/// The lead folder's state as a writer's worktree starts from it (docs/90
/// 5.1, D18): its `HEAD` (unpushed commits included, never `origin`) and,
/// when it has uncommitted work, a snapshot commit on that `HEAD` holding
/// it. The snapshot is the worker's base and what it is judged and landed
/// against; it never lands itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeadState {
    /// The lead's `HEAD`.
    pub head: String,
    /// The snapshot commit (parent [`Self::head`]), or `head` itself when
    /// nothing was carried.
    pub commit: String,
    /// Repository-relative paths carried: tracked changes, then untracked
    /// files.
    pub carried: Vec<String>,
    /// Paths left out, each with why (`ignored`, `over 1 MB`, `over the
    /// 20 MB total`).
    pub skipped: Vec<(String, String)>,
}

/// Capture the lead folder's state ([`LeadState`]) without touching its
/// files, its index or its stash: a temporary index copied from the real
/// one takes the tracked changes (`add -u`) and the untracked files git
/// does not ignore, each under [`CARRY_FILE_LIMIT`] and
/// [`CARRY_TOTAL_LIMIT`] in all (`git stash create` would leave untracked
/// files out); `write-tree`, then a commit of it on `HEAD` written as Baaz.
/// Ignored files are listed as skipped (a folder git ignores whole is one
/// entry). Blocks.
pub fn lead_state(folder: &Path) -> Result<LeadState, String> {
    let top = PathBuf::from(git_ok(folder, &["rev-parse", "--show-toplevel"]).map_err(|_| format!("{} is not a git repository.", folder.display()))?);
    let head = git_ok(&top, &["rev-parse", "--verify", "HEAD^{commit}"]).map_err(|_| "The project has no commit to start a worktree from.".to_owned())?;
    let mut skipped: Vec<(String, String)> = Vec::new();
    let mut carried_untracked: Vec<String> = Vec::new();
    let untracked = git(&top, &["ls-files", "-z", "--others", "--exclude-standard"], GIT_TIMEOUT).filter(|done| done.ok).ok_or("git ls-files failed")?;
    let mut total = 0u64;
    for rel in untracked.text.split('\0').filter(|path| !path.is_empty()) {
        let Ok(meta) = std::fs::symlink_metadata(top.join(rel)) else { continue };
        let size = if meta.file_type().is_symlink() { 0 } else { meta.len() };
        if size > CARRY_FILE_LIMIT {
            skipped.push((rel.to_owned(), "over 1 MB".to_owned()));
        } else if total + size > CARRY_TOTAL_LIMIT {
            skipped.push((rel.to_owned(), "over the 20 MB total".to_owned()));
        } else {
            total += size;
            carried_untracked.push(rel.to_owned());
        }
    }
    skipped.extend(ignored_in(&top).into_iter().map(|rel| (rel, "ignored".to_owned())));
    let index = PathBuf::from(git_ok(&top, &["rev-parse", "--git-path", "index"])?);
    let index = if index.is_absolute() { index } else { top.join(index) };
    let temp = index.with_file_name(format!("baaz-lead-{}.index", uuid::Uuid::new_v4().simple()));
    if index.is_file() {
        std::fs::copy(&index, &temp).map_err(|error| format!("{}: {error}", temp.display()))?;
    }
    // Literal: a file called `*.txt` is that file, never a glob.
    let env = [("GIT_INDEX_FILE", temp.as_os_str()), ("GIT_LITERAL_PATHSPECS", std::ffi::OsStr::new("1"))];
    let timeout = GIT_TIMEOUT;
    let tree = crate::checkpoints::git_in(&top, &["add", "-u"], &env, None, timeout)
        .and_then(|_| {
            if carried_untracked.is_empty() {
                return Ok(String::new());
            }
            let list = carried_untracked.join("\0");
            crate::checkpoints::git_in(&top, &["add", "--pathspec-from-file=-", "--pathspec-file-nul", "--"], &env, Some(&list), timeout)
        })
        .and_then(|_| crate::checkpoints::git_in(&top, &["write-tree"], &env, None, timeout));
    let _ = std::fs::remove_file(&temp);
    let tree = tree?;
    let head_tree = git_ok(&top, &["rev-parse", &format!("{head}^{{tree}}")])?;
    if tree == head_tree {
        return Ok(LeadState { commit: head.clone(), head, carried: Vec::new(), skipped });
    }
    let commit = crate::checkpoints::commit_tree(&top, &tree, Some(&head), "baaz: the lead's working tree, as a worker's base")?;
    let changed = git_ok(&top, &["diff-tree", "-r", "--no-renames", "--name-only", "-z", &head, &commit])?;
    let mut carried: Vec<String> = changed.split('\0').filter(|path| !path.is_empty() && !carried_untracked.iter().any(|u| u == path)).map(str::to_owned).collect();
    carried.extend(carried_untracked);
    Ok(LeadState { head, commit, carried, skipped })
}

/// What git ignores in `folder` (one it ignores whole is one entry, with a
/// `/`): no worktree cut from it has them. Blocks.
pub fn ignored_in(folder: &Path) -> Vec<String> {
    let listed = git(folder, &["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"], GIT_TIMEOUT).filter(|done| done.ok);
    listed.map(|done| done.text.split('\0').filter(|path| !path.is_empty()).map(str::to_owned).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------- create

/// What [`create`] makes.
pub struct CreateSpec<'a> {
    /// Baaz's state dir: the worktree goes under it, the row into its
    /// `baaz.db`.
    pub state_dir: &'a Path,
    /// The project's root (a git repository).
    pub project_root: &'a Path,
    /// The project's id, when it is adopted.
    pub project_id: Option<&'a str>,
    /// The branch prefix (Settings).
    pub branch_prefix: &'a str,
    /// The worktree's name, else a fresh `s-xxxxxx`.
    pub name: Option<&'a str>,
    /// The commit to cut it from, else [`resolve_base`]'s (a worker's starts
    /// at its lead's snapshot; a session branch: [`create_at_checkpoint`]).
    pub base: Option<&'a str>,
}

/// Make a worktree: resolve its base, reserve its row (and port block),
/// `git worktree add -b`, lock it, give it the ignored files the project declares.
/// Blocks; off the UI thread. A failure leaves no row and no folder.
pub fn create(spec: &CreateSpec) -> Result<Worktree, String> {
    create_from(spec).map(|(worktree, _)| worktree)
}

/// [`create`], also answering what it was cut from (docs/90 5.8: a new
/// worktree says which commit).
pub fn create_from(spec: &CreateSpec) -> Result<(Worktree, Base), String> {
    let root = spec.project_root;
    if git_ok(root, &["rev-parse", "--show-toplevel"]).is_err() {
        return Err(format!("{} is not a git repository.", root.display()));
    }
    let base = match spec.base {
        Some(commit) => Base { commit: commit.to_owned(), label: "checkpoint".to_owned() },
        None => resolve_base(root)?,
    };
    let parent = worktrees_root(spec.state_dir).join(project_folder(spec.project_id, root));
    let db_path = crate::db::path_in(spec.state_dir);
    let mut worktree = None;
    for _ in 0..8 {
        let name = spec.name.map(str::to_owned).unwrap_or_else(fresh_name);
        let path = parent.join(&name);
        if path.exists() {
            if spec.name.is_some() {
                return Err(format!("{} already exists.", path.display()));
            }
            continue;
        }
        let candidate = Worktree {
            id: uuid::Uuid::new_v4().to_string(),
            project_id: spec.project_id.map(str::to_owned),
            project_root: root.to_path_buf(),
            branch: format!("{}{name}", spec.branch_prefix),
            path,
            name,
            base: base.commit.clone(),
            port: 0,
            created_by_session: None,
            snapshot: None,
        };
        let row = candidate.clone();
        let reserved = crate::db::call(db_path.clone(), move |db| crate::db::worktrees::reserve(&db.conn, &row))
            .ok_or("Baaz's database is not available.")?;
        match reserved {
            Ok(Some(port)) => {
                worktree = Some(Worktree { port, ..candidate });
                break;
            }
            Ok(None) => return Err("Every worktree port block is taken.".to_owned()),
            // The path is already a row's (a folder deleted by hand): try
            // another name.
            Err(error) if spec.name.is_none() => crate::baaz_log!("worktree: {error}; trying another name"),
            Err(error) => return Err(error.to_string()),
        }
    }
    let worktree = worktree.ok_or("No free worktree name.")?;
    if let Err(error) = add_locked(&worktree) {
        let id = worktree.id.clone();
        let path = worktree.path.clone();
        crate::db::run(db_path, move |db| logged("removing the row of a worktree git refused", &path, crate::db::worktrees::delete(&db.conn, &id)));
        return Err(error);
    }
    give_declared(root, &worktree.path);
    remember_env(&worktree);
    crate::baaz_log!(
        "worktree: made {} on {} from {} ({}), ports {}–{}",
        worktree.path.display(),
        worktree.branch,
        base.label,
        &base.commit[..base.commit.len().min(12)],
        worktree.port,
        worktree.port + PORT_BLOCK - 1
    );
    Ok((worktree, base))
}

/// A session branch's worktree, as its turn's `checkpoint` left the files
/// (docs/90): cut from the commit the checkpoint was taken on, with
/// what was uncommitted then uncommitted again. The checkpoint itself is
/// Baaz's own commit and must never be one the branch lands.
pub fn create_at_checkpoint(spec: &CreateSpec, checkpoint: &str) -> Result<Worktree, String> {
    let Ok(head) = git_ok(spec.project_root, &["rev-parse", "--verify", "--quiet", &format!("{checkpoint}^1^{{commit}}")]) else {
        // Taken before the repository's first commit: there is no other base.
        return create(&CreateSpec { base: Some(checkpoint), ..*spec });
    };
    let worktree = create(&CreateSpec { base: Some(&head), ..*spec })?;
    if let Some(note) = put_back(&worktree, checkpoint, &head) {
        crate::baaz_log!("worktree: {}: {note}", worktree.path.display());
    }
    Ok(worktree)
}

/// One line saying what a new worktree was cut from: `From main · 7865768`.
pub fn base_line(base: &Base) -> String {
    let short = &base.commit[..base.commit.len().min(7)];
    let from = if base.label == "checkpoint" { "a turn's checkpoint" } else { base.label.as_str() };
    format!("From {from} · {short}")
}

// ------------------------------------------------------ a session's folder

/// What a session's folder is now (docs/90 5.8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderState {
    /// It is there (or is an archived worktree's, gone on purpose).
    Present,
    /// One of Baaz's worktrees, removed after its branch landed: the branch
    /// is gone or merged into the project root's `HEAD`. Its project root.
    Landed { root: PathBuf },
    /// Gone, and not that.
    Missing,
}

/// Look at `folder` (blocking): [`FolderState`]. A landed worktree's row,
/// cache entry and git's record of it go here ([`forget_landed`]), so
/// nothing shows its deleted branch again.
pub fn folder_state(state_dir: &Path, folder: &Path) -> FolderState {
    if folder.as_os_str().is_empty() || folder.is_dir() {
        return FolderState::Present;
    }
    let Some(worktree) = by_path(state_dir, folder) else { return FolderState::Missing };
    if worktree.snapshot.is_some() {
        return FolderState::Present;
    }
    let root = &worktree.project_root;
    if !root.is_dir() {
        return FolderState::Missing;
    }
    let tip = git_ok(root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{}^{{commit}}", worktree.branch)]).ok().filter(|tip| !tip.is_empty());
    let landed = match tip {
        None => true,
        Some(tip) => git_ok(root, &["merge-base", "--is-ancestor", &tip, "HEAD"]).is_ok(),
    };
    if !landed {
        return FolderState::Missing;
    }
    forget_landed(state_dir, &worktree);
    FolderState::Landed { root: root.clone() }
}

/// A landed worktree's folder is gone: git's record of it is pruned, and its
/// row and cache entry go (so no header or row shows its branch).
pub fn forget_landed(state_dir: &Path, worktree: &Worktree) {
    logged("git worktree prune", &worktree.path, git_ok(&worktree.project_root, &["worktree", "prune"]));
    forget(&worktree.path);
    let id = worktree.id.clone();
    logged_db("removing the row", &worktree.path, crate::db::call(crate::db::path_in(state_dir), move |db| crate::db::worktrees::delete(&db.conn, &id)));
    crate::baaz_log!("worktree: {} was removed after its branch {} landed; forgotten", worktree.path.display(), worktree.branch);
}

/// `git worktree add -b <branch> <path> <base>`, then the lock.
fn add_locked(worktree: &Worktree) -> Result<(), String> {
    if let Some(parent) = worktree.path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let path = worktree.path.to_string_lossy();
    git_ok(&worktree.project_root, &["worktree", "add", "--quiet", "-b", &worktree.branch, &path, &worktree.base])?;
    lock(worktree, "pending")
}

/// Lock the worktree for `owner` (a session id, or `pending` before one).
fn lock(worktree: &Worktree, owner: &str) -> Result<(), String> {
    let path = worktree.path.to_string_lossy();
    let reason = format!("baaz session {owner}");
    git_ok(&worktree.project_root, &["worktree", "lock", "--reason", &reason, &path]).map(drop)
}

fn unlock(worktree: &Worktree) {
    let path = worktree.path.to_string_lossy();
    logged("git worktree unlock", &worktree.path, git_ok(&worktree.project_root, &["worktree", "unlock", &path]));
}

/// Re-lock the worktree in the name of the session that now runs in it.
pub fn claim(worktree: &Worktree, session_id: &str) -> Result<(), String> {
    unlock(worktree);
    lock(worktree, session_id)
}

/// The reason git holds for the worktree's lock, when it is locked.
pub fn lock_reason(worktree: &Worktree) -> Option<String> {
    let list = git_ok(&worktree.project_root, &["worktree", "list", "--porcelain"]).ok()?;
    let target = worktree.path.canonicalize().unwrap_or_else(|_| worktree.path.clone());
    let mut current = None;
    for line in list.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            let path = PathBuf::from(path);
            current = Some(path.canonicalize().unwrap_or(path));
        } else if let Some(reason) = line.strip_prefix("locked") {
            if current.as_deref() == Some(target.as_path()) {
                return Some(reason.trim().to_owned());
            }
        }
    }
    None
}

/// Give `dest` the ignored files its project says a worktree needs: copies
/// of what `.worktreeinclude` and `copy` match, and links to what `link`
/// names (plan 101 F11). What did not work is logged; the worktree stands.
fn give_declared(root: &Path, dest: &Path) {
    let declared = crate::project::read(dest, root);
    let include = root.join(INCLUDE_FILE);
    let from = include.is_file().then(|| format!("--exclude-from={}", include.to_string_lossy()));
    let patterns: Vec<String> = from.into_iter().chain(declared.copy.iter().map(|pattern| format!("--exclude={pattern}"))).collect();
    match copy_matching(root, dest, &patterns) {
        Ok(0) => {}
        Ok(copied) => crate::baaz_log!("worktree: copied {copied} file(s) the project declares"),
        Err(error) => crate::baaz_log!("worktree: copying what the project declares stopped ({error})"),
    }
    for path in &declared.link {
        if let Err(why) = link_declared(root, dest, path) {
            crate::baaz_log!("worktree: {path} was not linked into {} ({why})", dest.display());
        }
    }
}

/// Link `rel` in `dest` to the project folder's: only an ignored path (any
/// other would show as the worker's own change), and only one that is not
/// there yet. Where git ignores it as a folder only, a real folder of links
/// stands in, which git ignores too.
fn link_declared(root: &Path, dest: &Path, rel: &str) -> Result<(), String> {
    let rel = rel.trim().trim_end_matches('/');
    let inside = !rel.is_empty() && Path::new(rel).components().all(|part| matches!(part, std::path::Component::Normal(_)));
    if !inside {
        return Err("name a path inside the project".into());
    }
    let (source, target) = (root.join(rel), dest.join(rel));
    if source.symlink_metadata().is_err() {
        return Err("the project folder has none".into());
    }
    if target.symlink_metadata().is_ok() {
        return Err("the worktree has one".into());
    }
    let ignored = |path: &str| git(dest, &["check-ignore", "-q", "--", path], GIT_TIMEOUT).is_some_and(|done| done.ok);
    let folder_only = !ignored(rel) && source.is_dir() && ignored(&format!("{rel}/"));
    if !folder_only && !ignored(rel) {
        return Err("git does not ignore it".into());
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    if folder_only {
        return if link_folder(&source, &target, rel) { Ok(()) } else { Err("its folder could not be made".into()) };
    }
    std::os::unix::fs::symlink(&source, &target).map_err(|error| error.to_string())
}

/// Copy the untracked, ignored files under `root` that `patterns` (git's
/// `--exclude…` arguments) match into `dest` at the same relative paths,
/// skipping any already there. Only the patterns' matches are listed (git
/// walks; nothing here globs a tree). Returns how many were copied.
fn copy_matching(root: &Path, dest: &Path, patterns: &[String]) -> Result<usize, String> {
    if patterns.is_empty() {
        return Ok(0);
    }
    let args: Vec<&str> = ["ls-files", "-z", "--others", "--ignored"].into_iter().chain(patterns.iter().map(String::as_str)).collect();
    let listed = git(root, &args, GIT_TIMEOUT)
        .filter(|done| done.ok)
        .ok_or("git ls-files failed")?;
    let matched: Vec<&str> = listed.text.split('\0').filter(|path| !path.is_empty()).collect();
    if matched.is_empty() {
        return Ok(0);
    }
    // Of those, the ones the project itself ignores: a matching file git
    // would show as untracked is the person's work, not a local secret.
    let stdin = matched.join("\0");
    let ignored = spawn("git", root, &["check-ignore", "-z", "--stdin"], Some(&stdin), false)
        .and_then(|job| job.finish(Instant::now() + GIT_TIMEOUT))
        .map(|done| done.text)
        .unwrap_or_default();
    let mut copied = 0;
    for rel in ignored.split('\0').filter(|path| !path.is_empty()) {
        let source = root.join(rel);
        let target = dest.join(rel);
        if !source.is_file() || target.exists() {
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        // `fs::copy` is `clonefile` on APFS: no bytes move.
        std::fs::copy(&source, &target).map_err(|error| format!("{rel}: {error}"))?;
        copied += 1;
    }
    Ok(copied)
}

/// The names of the folders a project's installed dependencies live in,
/// which [`lend_dependencies`] gives a task's worktree and a session's own
/// (docs/90 5.15). Build output
/// (`target`, `dist`, `build`, `.next`) is never one: a worker's build
/// writes there, and the lead's must stay the lead's.
pub const DEPENDENCY_FOLDERS: [&str; 6] = ["node_modules", ".venv", "venv", "vendor", "bower_components", "__pypackages__"];

/// The dependency folders [`lend_dependencies`] gave a worktree, by how.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lent {
    /// Cloned (copy-on-write): the worktree's own, written there only.
    pub cloned: Vec<String>,
    /// Linked, because cloning failed (another filesystem): a write through
    /// one lands in the lead's folder.
    pub linked: Vec<String>,
    /// Left out, each with the lockfile that differs between the lead and
    /// the worktree (`package-lock.json`, `composer.lock`, …): the lead's packages were
    /// installed for other code, so the worktree installs its own.
    pub skipped: Vec<(String, String)>,
}

impl Lent {
    /// Nothing was given.
    pub fn is_empty(&self) -> bool {
        self.cloned.is_empty() && self.linked.is_empty()
    }
}

/// docs/90 5.10, 5.11, 5.15 (a session's own
/// worktree too): give `worktree` the lead (or project) folder's
/// installed dependencies, so a check (and the worker's own commands) run
/// there as they do in the lead. Each git-ignored folder of the lead's
/// named in [`DEPENDENCY_FOLDERS`] (at any depth: a workspace's
/// `packages/a/node_modules` too) that the worktree lacks is made in the
/// worktree as a copy-on-write clone (APFS `clonefile`: no bytes move), so
/// it is the worker's own — writable inside its sandbox (vite writes under
/// `node_modules/.vite-temp`) — and the lead's folder is never written. A
/// real folder, which git's `node_modules/` pattern ignores, so the
/// worktree stays clean and nothing is committed, landed or preserved for
/// it; it goes with the worktree's folder. Only when cloning fails (not
/// APFS, another volume) is it a real folder of links to the lead's
/// entries instead, said in the log. One the worktree already has (the
/// worker installed its own) is left alone, and so is one whose lockfile
/// differs between the two folders ([`Lent::skipped`]): its packages were
/// installed for other code. Blocks (a large folder clones in seconds):
/// callers run it off the UI thread.
pub fn lend_dependencies(lead: &Path, worktree: &Path) -> Lent {
    let Some(listed) = git(lead, &["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"], GIT_TIMEOUT).filter(|done| done.ok) else {
        return Lent::default();
    };
    let mut lent = Lent::default();
    for rel in listed.text.split('\0').filter_map(|path| path.strip_suffix('/')) {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        if !DEPENDENCY_FOLDERS.contains(&name) {
            continue;
        }
        let (source, target) = (lead.join(rel), worktree.join(rel));
        let parent_there = target.parent().is_some_and(Path::is_dir);
        if !source.is_dir() || target.symlink_metadata().is_ok() || !parent_there {
            continue;
        }
        if let Some(lockfile) = lockfile_differs(name, source.parent(), target.parent()) {
            let shown = Path::new(rel).parent().map_or_else(|| lockfile.to_owned(), |dir| dir.join(lockfile).to_string_lossy().into_owned());
            crate::baaz_log!("worktree: left the lead's {rel} out of {}: {shown} differs, so its packages are for other code", worktree.display());
            lent.skipped.push((rel.to_owned(), shown));
            continue;
        }
        match clone_folder(&source, &target) {
            Ok(()) => lent.cloned.push(rel.to_owned()),
            Err(why) => {
                crate::baaz_log!("worktree: could not clone the lead's {rel} into {} ({why}); linking it instead — writes there land in the lead's folder", worktree.display());
                // A failed clone may leave a part behind: it is ours (the
                // target was not there), so it goes before the links.
                if target.symlink_metadata().is_ok() {
                    let _ = std::fs::remove_dir_all(&target);
                }
                if link_folder(&source, &target, rel) {
                    lent.linked.push(rel.to_owned());
                }
            }
        }
    }
    if !lent.cloned.is_empty() {
        crate::baaz_log!("worktree: cloned the lead's {} into {}", lent.cloned.join(", "), worktree.display());
    }
    if !lent.linked.is_empty() {
        crate::baaz_log!("worktree: linked the lead's {} into {}", lent.linked.join(", "), worktree.display());
    }
    lent
}

/// A copy-on-write clone of the folder `source` at `target` (which must
/// not exist): `clonefile(2)`, which clones a whole tree on APFS. Fails on
/// another filesystem, across volumes, and off macOS.
/// The lockfiles that say what a dependency folder was installed for, by
/// the folder's name ([`DEPENDENCY_FOLDERS`]).
fn lockfiles(folder: &str) -> &'static [&'static str] {
    match folder {
        "node_modules" => &["package-lock.json", "npm-shrinkwrap.json", "yarn.lock", "pnpm-lock.yaml", "bun.lock", "bun.lockb"],
        "vendor" => &["composer.lock", "Gemfile.lock", "go.sum"],
        ".venv" | "venv" => &["uv.lock", "poetry.lock", "Pipfile.lock", "pdm.lock", "requirements.txt"],
        "__pypackages__" => &["pdm.lock"],
        "bower_components" => &["bower.json"],
        _ => &[],
    }
}

/// The first lockfile beside a dependency folder that is not the same in
/// the lead's folder and the worktree's (one missing on one side counts),
/// or `None` when they all agree. Lending a folder installed for other
/// code is how the owner's worktree of `main` got `tenx`'s packages (21 Dec
/// 2026). A project with no lockfile at all is lent as before.
fn lockfile_differs(folder: &str, lead_dir: Option<&Path>, worktree_dir: Option<&Path>) -> Option<&'static str> {
    let (lead_dir, worktree_dir) = (lead_dir?, worktree_dir?);
    lockfiles(folder).iter().copied().find(|name| std::fs::read(lead_dir.join(name)).ok() != std::fs::read(worktree_dir.join(name)).ok())
}

fn clone_folder(source: &Path, target: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let from = std::ffi::CString::new(source.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        let to = std::ffi::CString::new(target.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: two NUL-terminated paths that live across the call.
        if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) } == 0 {
            return Ok(());
        }
        Err(std::io::Error::last_os_error().to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (source, target);
        Err("no clonefile here".into())
    }
}

/// 5.10's fallback: `target` as a real folder whose entries are links to
/// `source`'s. False when the folder could not be made.
fn link_folder(source: &Path, target: &Path, rel: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(source) else { return false };
    if std::fs::create_dir(target).is_err() {
        return false;
    }
    for entry in entries.flatten() {
        if let Err(error) = std::os::unix::fs::symlink(entry.path(), target.join(entry.file_name())) {
            crate::baaz_log!("worktree: linking {rel}/{} failed ({error})", entry.file_name().to_string_lossy());
        }
    }
    true
}

// ----------------------------------------------------------- project.toml

pub use crate::project::ProjectConfig;

// ----------------------------------------------------------------- setup

/// How a worktree's setup went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupOutcome {
    /// The project declares no `setup`.
    NotDeclared,
    /// It ran before, for this worktree: never twice.
    AlreadyRan,
    /// It is not what the person agreed to for this project: what it says
    /// now ([`setup_agreement`], with its teardown when one is declared).
    /// Nothing ran and the worktree's stamp is unset.
    NotAgreed(String),
    /// It ran and exited 0.
    Ran,
    /// It ran and failed (or timed out, or would not start): why, for the
    /// log and the session's notice. The worktree stays.
    Failed(String),
}

/// Plan 101 F3: the setup command `worktree` would wait on the person
/// for — declared, not yet run there, and not the one they agreed to
/// (`agreed`) — or `None` when nothing would ask. Blocks.
pub fn setup_waits(state_dir: &Path, worktree: &Worktree, agreed: Option<&str>) -> Option<String> {
    let config = crate::project::read(&worktree.path, &worktree.project_root);
    let setup = config.setup.clone()?;
    let id = worktree.id.clone();
    if crate::db::call(crate::db::path_in(state_dir), move |db| crate::db::worktrees::setup_ran(&db.conn, &id)) == Some(Ok(true)) {
        return None;
    }
    let agreement = setup_agreement(&config).unwrap_or(setup);
    (agreed != Some(agreement.as_str())).then_some(agreement)
}

/// Run the project's `setup` in `worktree`, once: the row's stamp says
/// whether it already ran, and is set before the script starts (a setup
/// that crashed Baaz is not run again on the next open). `base_env` is
/// what the script inherits before [`Worktree::env`]; `timeout` bounds it,
/// after which its whole group is killed. Anyone who can write the project's
/// file, an agent too, decides what `setup` says, so only the command the
/// person agreed to (`agreed`) runs. Blocks; off the UI thread.
pub fn run_setup_once(
    state_dir: &Path,
    worktree: &Worktree,
    agreed: Option<&str>,
    base_env: &[(OsString, OsString)],
    timeout: Duration,
) -> SetupOutcome {
    let config = crate::project::read(&worktree.path, &worktree.project_root);
    let Some(setup) = config.setup.clone() else { return SetupOutcome::NotDeclared };
    let db_path = crate::db::path_in(state_dir);
    let id = worktree.id.clone();
    let ran = crate::db::call(db_path.clone(), move |db| crate::db::worktrees::setup_ran(&db.conn, &id));
    match ran {
        Some(Ok(false)) => {}
        Some(Ok(true)) => return SetupOutcome::AlreadyRan,
        Some(Err(error)) => return SetupOutcome::Failed(format!("the worktree's row did not read ({error})")),
        None => return SetupOutcome::Failed("Baaz's database is not available".to_owned()),
    }
    let agreement = setup_agreement(&config).unwrap_or_else(|| setup.clone());
    if agreed != Some(agreement.as_str()) {
        return SetupOutcome::NotAgreed(agreement);
    }
    let id = worktree.id.clone();
    logged_db("recording that setup ran", &worktree.path, crate::db::call(db_path, move |db| crate::db::worktrees::mark_setup(&db.conn, &id)));
    let log = worktree.setup_log();
    let outcome = run_script(&setup, worktree, &worktree.path, base_env, &log, timeout);
    match &outcome {
        SetupOutcome::Ran => crate::baaz_log!("worktree: setup ran in {}", worktree.path.display()),
        SetupOutcome::Failed(why) => {
            crate::baaz_log!("worktree: setup failed in {} ({why}); see {}", worktree.path.display(), log.display());
        }
        _ => {}
    }
    outcome
}

/// Where the person's yes to each project's setup is kept, in the state
/// folder: project folder → [`setup_agreement`]. The app writes it.
pub const SETUP_AGREED_FILE: &str = "setup-commands.json";

/// What a setup's agreement adds when the project declares a teardown too:
/// the person agrees to both at once, and to both again when either changes.
const TEARDOWN_MARK: &str = "\n# and when the worktree goes:\n";

/// How long a teardown may take before its group is killed. A teardown never
/// holds a removal up for longer.
pub const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(120);

/// What the person agrees to before a worktree's setup runs: the `setup`,
/// and the `teardown` under it when there is one (plan 100 §5.3). `None`
/// when no setup is declared.
pub fn setup_agreement(config: &ProjectConfig) -> Option<String> {
    let setup = config.setup.clone()?;
    Some(match &config.teardown {
        Some(teardown) => format!("{setup}{TEARDOWN_MARK}{teardown}"),
        None => setup,
    })
}

/// The teardown the person agreed to in `project_root`, read from
/// [`SETUP_AGREED_FILE`].
fn agreed_teardown(state_dir: &Path, project_root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(state_dir.join(SETUP_AGREED_FILE)).ok()?;
    let map: std::collections::BTreeMap<String, String> = serde_json::from_str(&text).ok()?;
    map.get(&*project_root.to_string_lossy())?.split_once(TEARDOWN_MARK).map(|(_, teardown)| teardown.to_owned())
}

/// How a worktree's teardown went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TeardownOutcome {
    /// The project declares no `teardown`.
    NotDeclared,
    /// Its setup never ran here, so there is nothing to undo.
    NotSetUp,
    /// It is not the teardown the person agreed to: nothing ran.
    NotAgreed,
    /// It ran and exited 0; the row's setup stamp is cleared, so a restore
    /// sets the worktree up again.
    Ran,
    /// It ran and failed, or timed out: why. The removal goes on.
    Failed(String),
}

/// What became of teardowns that did not run cleanly, for the app to tell
/// the person ([`take_teardown_notes`]): removals run off the UI thread,
/// through many paths, and none of them may fail for it.
fn teardown_notes() -> &'static std::sync::Mutex<Vec<String>> {
    static NOTES: std::sync::OnceLock<std::sync::Mutex<Vec<String>>> = std::sync::OnceLock::new();
    NOTES.get_or_init(Default::default)
}

/// The teardown notes since the last call, oldest first.
pub fn take_teardown_notes() -> Vec<String> {
    std::mem::take(&mut *teardown_notes().lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// Run the project's `teardown` for `worktree`, which is about to go
/// (plan 100 §5.3): in its folder, or in the project folder with the
/// worktree's variables when the folder is gone already. Only when its setup
/// ran, and only the teardown the person agreed to with that setup. Never
/// blocks the removal for more than [`TEARDOWN_TIMEOUT`], and a failure is
/// only noted. Called by [`discard_unused`], [`archive`] and [`move_back`],
/// which every other removal goes through. Blocks.
pub fn run_teardown(state_dir: &Path, worktree: &Worktree) -> TeardownOutcome {
    let dir = if worktree.path.is_dir() { worktree.path.clone() } else { worktree.project_root.clone() };
    let config = crate::project::read(&dir, &worktree.project_root);
    let Some(teardown) = config.teardown else { return TeardownOutcome::NotDeclared };
    let db_path = crate::db::path_in(state_dir);
    let id = worktree.id.clone();
    if !matches!(crate::db::call(db_path.clone(), move |db| crate::db::worktrees::setup_stamped(&db.conn, &id)), Some(Ok(true))) {
        return TeardownOutcome::NotSetUp;
    }
    let name = worktree.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    if agreed_teardown(state_dir, &worktree.project_root).as_deref() != Some(teardown.as_str()) {
        crate::baaz_log!("worktree: teardown not run for {} (not the one agreed to)", worktree.path.display());
        note_teardown(format!("The project's teardown was not run for {name}: it is new or changed since you agreed to it."));
        return TeardownOutcome::NotAgreed;
    }
    let mut base: Vec<(OsString, OsString)> = std::env::vars_os().filter(|(key, _)| key != "PATH").collect();
    base.push(("PATH".into(), provider::env_path::login_path().to_owned()));
    let log = worktree.setup_log();
    let outcome = match run_script(&teardown, worktree, &dir, &base, &log, TEARDOWN_TIMEOUT) {
        SetupOutcome::Ran => {
            let id = worktree.id.clone();
            logged_db("clearing the setup stamp", &worktree.path, crate::db::call(db_path, move |db| crate::db::worktrees::clear_setup(&db.conn, &id)));
            crate::baaz_log!("worktree: teardown ran for {}", worktree.path.display());
            TeardownOutcome::Ran
        }
        SetupOutcome::Failed(why) => {
            crate::baaz_log!("worktree: teardown failed for {} ({why}); see {}", worktree.path.display(), log.display());
            note_teardown(format!("The project's teardown failed for {name} ({why}); what its setup made may still be there."));
            TeardownOutcome::Failed(why)
        }
        other => TeardownOutcome::Failed(format!("{other:?}")),
    };
    outcome
}

fn note_teardown(note: String) {
    teardown_notes().lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(note);
}

/// The line of a failed setup's log that says what went wrong, for the
/// toast that reports it (21 Dec 2026: "failed (exit 1)" told the owner
/// nothing, and the toast cut it short). The last line that reads as an
/// error, with terminal colour codes removed, passing over stack frames and
/// bare headings such as `error during build:`; its `Error [CODE]:` or
/// `error:` lead dropped; at most [`SETUP_LINE_MAX`] characters. Else the
/// last line with words. `None` when the log is empty or unreadable.
pub fn setup_error_line(log: &Path) -> Option<String> {
    let bytes = std::fs::read(log).ok()?;
    let tail = &bytes[bytes.len().saturating_sub(64 * 1024)..];
    let text = strip_colour(&String::from_utf8_lossy(tail));
    let lines: Vec<&str> =
        text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with("at ") && line.chars().any(char::is_alphanumeric)).collect();
    let reads_as_error = |line: &&&str| {
        let lower = line.to_lowercase();
        !line.ends_with(':') && ["error", "failed", "not found", "cannot", "no such"].iter().any(|word| lower.contains(word))
    };
    let line = lines.iter().rev().find(reads_as_error).or_else(|| lines.last())?;
    let line = match line.split_once(": ") {
        Some((lead, rest)) if lead.len() <= 40 && lead.to_lowercase().starts_with("error") && !rest.trim().is_empty() => rest.trim(),
        _ => line,
    };
    Some(if line.chars().count() > SETUP_LINE_MAX {
        format!("{}…", line.chars().take(SETUP_LINE_MAX).collect::<String>().trim_end())
    } else {
        line.to_owned()
    })
}

/// How long [`setup_error_line`]'s answer may be, in characters.
pub const SETUP_LINE_MAX: usize = 120;

/// `text` without its ANSI escape sequences (`ESC [ … letter`).
fn strip_colour(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        }
    }
    out
}

/// `sh -c <script>` in the worktree, in a new session (its own process
/// group), output appended to `log`.
fn run_script(script: &str, worktree: &Worktree, dir: &Path, base_env: &[(OsString, OsString)], log: &Path, timeout: Duration) -> SetupOutcome {
    use provider::session_spawn::{spawn_in_new_session, FileAction};
    let mut ours = worktree.full_env();
    let login = base_env.iter().find(|(key, _)| key == "PATH").map(|(_, value)| value.to_string_lossy().into_owned()).unwrap_or_default();
    if let Some(path) = crate::project::path_with(&crate::project::read(&worktree.path, &worktree.project_root).path, &login) {
        ours.push(("PATH".to_owned(), path));
    }
    let mut env: Vec<(OsString, OsString)> =
        base_env.iter().filter(|(key, _)| !ours.iter().any(|(name, _)| key == name.as_str())).cloned().collect();
    env.extend(ours.into_iter().map(|(key, value)| (OsString::from(key), OsString::from(value))));
    let spawned = spawn_in_new_session(
        std::ffi::OsStr::new("/bin/sh"),
        &[OsString::from("-c"), OsString::from(script)],
        &env,
        &[
            FileAction::Open { fd: 0, path: OsString::from("/dev/null"), flags: libc::O_RDONLY },
            FileAction::Open {
                fd: 1,
                path: log.as_os_str().to_owned(),
                flags: libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
            },
            FileAction::Dup2 { from: 1, to: 2 },
            FileAction::Chdir(dir.as_os_str().to_owned()),
        ],
    );
    let pid = match spawned {
        Ok(pid) => pid,
        Err(error) => return SetupOutcome::Failed(format!("sh did not start ({error})")),
    };
    let deadline = Instant::now() + timeout;
    loop {
        let mut status = 0;
        // SAFETY: waits on our own child, without blocking.
        let reaped = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if reaped == pid {
            return if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
                SetupOutcome::Ran
            } else if libc::WIFEXITED(status) {
                SetupOutcome::Failed(format!("exit {}", libc::WEXITSTATUS(status)))
            } else {
                SetupOutcome::Failed("it was killed".to_owned())
            };
        }
        if reaped < 0 {
            return SetupOutcome::Failed("it could not be waited on".to_owned());
        }
        if Instant::now() >= deadline {
            // SAFETY: the script leads its own group (`POSIX_SPAWN_SETSID`):
            // this kills it and everything it started, then reaps it.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
                libc::waitpid(pid, &mut status, 0);
            }
            return SetupOutcome::Failed(format!("it ran past {}s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ------------------------------------------------------- plain-session ports

/// The block a Run of a session in no worktree gets: the
/// highest block whose first port is not in `taken` (blocks this run's
/// other Run tabs hold) and that `free` says nothing listens on. From the
/// top down, where [`create`]'s rows fill from the bottom up, so the two
/// meet only when two thousand blocks are in use. Held for the life of the
/// Run's terminal tab, never written to the database. `None` when no block
/// is free.
pub fn run_port_block(taken: &[u16], free: impl Fn(u16) -> bool) -> Option<u16> {
    (0..PORT_BLOCKS)
        .rev()
        .map(|block| PORT_BASE + block * PORT_BLOCK)
        .find(|port| !taken.contains(port) && free(*port))
}

/// Whether nothing on this Mac listens on `port` at 127.0.0.1: a bind
/// that succeeds (and is let go at once). What [`run_port_block`] asks of
/// a block's first port.
pub fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// What a Run of a session in no worktree is started with: the project
/// folder as `BAAZ_PROJECT_ROOT` and its block (`BAAZ_PORT`,
/// `BAAZ_PORT_COUNT`). No `BAAZ_WORKTREE_PATH`: there is none.
pub fn plain_env(folder: &Path, port: u16) -> Vec<(String, String)> {
    vec![
        ("BAAZ_PROJECT_ROOT".to_owned(), folder.to_string_lossy().into_owned()),
        ("BAAZ_PORT".to_owned(), port.to_string()),
        ("BAAZ_PORT_COUNT".to_owned(), PORT_BLOCK.to_string()),
    ]
}

// ------------------------------------------------------------- lookups

/// The worktree whose folder is `folder`, from `state_dir`'s database.
pub fn by_path(state_dir: &Path, folder: &Path) -> Option<Worktree> {
    let folder = folder.to_path_buf();
    let found = crate::db::read(crate::db::path_in(state_dir), move |db| crate::db::worktrees::by_path(&db.conn, &folder).ok().flatten())
        .flatten();
    if let Some(worktree) = &found {
        remember_env(worktree);
    }
    found
}

/// The variables a session running in `folder` is started with: the
/// worktree's [`Worktree::full_env`] when `folder` is one of Baaz's live
/// worktrees with a row, else none. Reads the database only for a folder under
/// [`worktrees_root`]; what it finds is remembered for
/// [`cached_env_for_folder`].
pub fn env_for_folder(state_dir: &Path, folder: &Path) -> Vec<(String, String)> {
    if !is_worktree_folder(state_dir, folder) {
        return Vec::new();
    }
    by_path(state_dir, folder).filter(|worktree| worktree.snapshot.is_none()).map(|worktree| worktree.full_env()).unwrap_or_default()
}

/// What this run knows of each live worktree, by folder: filled by
/// [`create`], [`restore`], [`remember_all`] and every [`by_path`] that
/// finds a live row, emptied by [`discard_unused`], [`archive`] and
/// [`move_back`]. Lets the UI thread start a terminal with a worktree's
/// variables, and name its branch on a sidebar row, without touching the
/// database.
type Cache = std::sync::Mutex<std::collections::HashMap<PathBuf, Worktree>>;

fn cache() -> &'static Cache {
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn cached<T>(work: impl FnOnce(&mut std::collections::HashMap<PathBuf, Worktree>) -> T) -> T {
    work(&mut cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// The spellings a folder is looked up by: as named, and as the disk
/// resolves it (a sidebar row's folder is canonical; `/var` is
/// `/private/var` on a Mac).
fn spellings(folder: &Path) -> Vec<PathBuf> {
    let mut keys = vec![folder.to_path_buf()];
    if let Ok(real) = folder.canonicalize() {
        if real != folder {
            keys.push(real);
        }
    }
    keys
}

fn remember_env(worktree: &Worktree) {
    if worktree.snapshot.is_none() {
        let keys = spellings(&worktree.path);
        cached(|map| {
            for key in keys {
                map.insert(key, worktree.clone());
            }
        });
    }
}

fn forget(folder: &Path) {
    cached(|map| map.retain(|key, worktree| key != folder && worktree.path != folder));
}

/// [`env_for_folder`] from what this run already knows, without the
/// database (the project's two small files are read): empty for a folder
/// no lookup or create has named yet.
pub fn cached_env_for_folder(folder: &Path) -> Vec<(String, String)> {
    cached(|map| map.get(folder).cloned()).map(|worktree| worktree.full_env()).unwrap_or_default()
}

/// The live worktree in `folder`, from what this run already knows (no
/// database): `None` for any other folder.
pub fn cached_worktree_for_folder(folder: &Path) -> Option<Worktree> {
    cached(|map| map.get(folder).cloned())
}

/// The branch of the live worktree in `folder`, from what this run
/// already knows (no database): `None` for any other folder.
pub fn cached_branch_for_folder(folder: &Path) -> Option<String> {
    cached(|map| map.get(folder).map(|worktree| worktree.branch.clone()))
}

/// Every worktree row that is not archived (its folder should be there).
/// Blocks.
pub fn live_rows(state_dir: &Path) -> Vec<Worktree> {
    let rows = crate::db::read(crate::db::path_in(state_dir), |db| crate::db::worktrees::list(&db.conn).ok())
        .flatten()
        .unwrap_or_default();
    rows.into_iter().filter(|worktree| worktree.snapshot.is_none()).collect()
}

/// Read every live worktree row into the cache once ([`cached_branch_for_folder`],
/// [`cached_env_for_folder`]): what a launch does before the sidebar names
/// branches. Returns how many it knows. Blocks; off the UI thread.
pub fn remember_all(state_dir: &Path) -> usize {
    let live = live_rows(state_dir);
    let count = live.len();
    for worktree in &live {
        remember_env(worktree);
    }
    count
}

/// Tie the session `(provider, id)` to the worktree in `folder`, and lock
/// the worktree in that session's name. Queued on the database writer
/// after the session's own record, so the row it updates exists; the
/// relock runs on the caller's thread. `false` when `folder` is no
/// worktree of Baaz's.
pub fn link_session(state_dir: &Path, provider: &str, session_id: &str, folder: &Path) -> bool {
    let (provider_key, id, path) = (provider.to_owned(), session_id.to_owned(), folder.to_path_buf());
    let linked = crate::db::call(crate::db::path_in(state_dir), move |db| {
        crate::db::worktrees::link_session(&db.conn, &provider_key, &id, &path)
    });
    match linked {
        Some(Ok(true)) => {}
        Some(Ok(false)) | None => return false,
        Some(Err(error)) => {
            crate::baaz_log!("worktree: linking session {session_id} failed ({error})");
            return false;
        }
    }
    if let Some(worktree) = by_path(state_dir, folder) {
        if let Err(error) = claim(&worktree, session_id) {
            crate::baaz_log!("worktree: relocking {} failed ({error})", folder.display());
        }
    }
    true
}

// --------------------------------------------------------------- discard

/// Remove a worktree nobody used: an unsent draft's, discarded, or an
/// ended task's with nothing committed ([`release_ended_task`]). Only when
/// clean — `git worktree remove` without `--force` refuses a worktree with
/// changes or untracked files, and so does this; such a worktree stays,
/// locked. Its branch goes too when it still points at the base (nothing
/// was committed on it), and its row. `Ok(false)`: kept, because it has
/// changes.
pub fn discard_unused(state_dir: &Path, worktree: &Worktree) -> Result<bool, String> {
    let db_path = crate::db::path_in(state_dir);
    if worktree.path.exists() {
        let status = git_ok(&worktree.path, &["status", "--porcelain"])?;
        if !status.is_empty() {
            crate::baaz_log!("worktree: {} has changes; kept", worktree.path.display());
            return Ok(false);
        }
        run_teardown(state_dir, worktree);
        unlock(worktree);
        let path = worktree.path.to_string_lossy();
        if let Err(error) = git_ok(&worktree.project_root, &["worktree", "remove", &path]) {
            logged("putting the lock back", &worktree.path, lock(worktree, worktree.created_by_session.as_deref().unwrap_or("pending")));
            return Err(error);
        }
    } else {
        run_teardown(state_dir, worktree);
        logged("git worktree prune", &worktree.path, git_ok(&worktree.project_root, &["worktree", "prune"]));
    }
    let tip = git_ok(&worktree.project_root, &["rev-parse", "--verify", &format!("refs/heads/{}^{{commit}}", worktree.branch)]);
    if tip.as_deref() == Ok(worktree.base.as_str()) {
        logged("deleting its unused branch", &worktree.path, git_ok(&worktree.project_root, &["branch", "-D", &worktree.branch]));
    }
    let setup_log = worktree.setup_log();
    if setup_log.exists() {
        logged("removing its setup log", &worktree.path, std::fs::remove_file(&setup_log));
    }
    forget(&worktree.path);
    let id = worktree.id.clone();
    logged_db("removing the row", &worktree.path, crate::db::call(db_path, move |db| crate::db::worktrees::delete(&db.conn, &id)));
    crate::baaz_log!("worktree: removed unused {}", worktree.path.display());
    Ok(true)
}

/// What [`release_ended_task`] did with an ended task's worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Released {
    /// Nothing was committed on it: the folder is gone and git's lock with
    /// it (a clean one with its branch and row, [`discard_unused`]; one with
    /// uncommitted work saved first, [`archive`], branch kept).
    Removed,
    /// It holds commits beyond its base: kept, locked, until its lead
    /// session is archived ([`archive`] then).
    Kept,
}

/// A task ended Stopped or failed (docs/90 5.6, D20): its worktree goes at
/// once when its branch has no commit beyond its base — removed outright
/// when clean, else archived under `key` so the uncommitted work is kept in
/// a ref — and is kept while it holds commits. An archived worktree is
/// already gone. Blocks.
pub fn release_ended_task(state_dir: &Path, worktree: &Worktree, key: &str) -> Result<Released, String> {
    if worktree.snapshot.is_some() {
        return Ok(Released::Removed);
    }
    let tip = git_ok(&worktree.project_root, &["rev-parse", "--verify", &format!("refs/heads/{}^{{commit}}", worktree.branch)]).ok();
    let committed = tip.is_some_and(|tip| tip != worktree.base);
    if committed {
        return Ok(Released::Kept);
    }
    if !discard_unused(state_dir, worktree)? {
        archive(state_dir, worktree, key)?;
    }
    Ok(Released::Removed)
}

// ------------------------------------------------------------- lifecycle

/// The prefix of every preserved ref: `refs/baaz/preserved/<key>`, the key
/// the session row's uuid.
pub const PRESERVED_PREFIX: &str = "refs/baaz/preserved/";

/// Write the worktree's uncommitted and untracked work (ignored files
/// aside) to `refs/baaz/preserved/<key>`: the folder's
/// whole state as a tree through a temporary index
/// ([`crate::checkpoints::write_tree`], the mechanism the turn checkpoints
/// share), a commit of it on the branch head written as Baaz, `update-ref`.
/// Never touches the worktree's files, its index or the person's stash. A
/// clean worktree preserves too: its commit's tree is the head's. Blocks.
pub fn preserve(worktree: &Worktree, key: &str) -> Result<Snapshot, String> {
    let dir = &worktree.path;
    let head = git_ok(dir, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let tree = crate::checkpoints::write_tree(dir)?;
    let message = format!("baaz: preserved {}", worktree.path.display());
    let commit = crate::checkpoints::commit_tree(dir, &tree, Some(&head), &message)?;
    let reference = format!("{PRESERVED_PREFIX}{key}");
    git_ok(dir, &["update-ref", &reference, &commit])?;
    crate::baaz_log!("worktree: preserved {} as {reference} ({})", worktree.path.display(), &commit[..commit.len().min(12)]);
    Ok(Snapshot { reference: Some(reference), head })
}

/// Unlock and remove the worktree's folder: `git worktree remove`, and
/// `--force` only when that refuses (changes or untracked files), which the
/// caller has already preserved and recorded. A folder already gone is
/// pruned from git's list. On failure the lock is put back.
fn remove_folder(worktree: &Worktree) -> Result<(), String> {
    if !worktree.path.exists() {
        logged("git worktree prune", &worktree.path, git_ok(&worktree.project_root, &["worktree", "prune"]));
        return Ok(());
    }
    unlock(worktree);
    let path = worktree.path.to_string_lossy();
    if git_ok(&worktree.project_root, &["worktree", "remove", &path]).is_ok() {
        return Ok(());
    }
    if let Err(error) = git_ok(&worktree.project_root, &["worktree", "remove", "--force", &path]) {
        logged("putting the lock back", &worktree.path, lock(worktree, worktree.created_by_session.as_deref().unwrap_or("pending")));
        return Err(error);
    }
    Ok(())
}

/// The snapshot of a worktree about to go: [`preserve`] when its folder
/// holds work git would keep (a change or an untracked file), else just
/// the branch's tip — a clean folder, or one whose only extras are
/// ignored (a worker's `node_modules`), leaves no preserved ref behind; nothing else is left to keep.
fn snapshot_of(worktree: &Worktree, key: &str) -> Result<Snapshot, String> {
    if worktree.path.exists() {
        let clean = git_ok(&worktree.path, &["status", "--porcelain"]).is_ok_and(|status| status.is_empty());
        if !clean {
            return preserve(worktree, key);
        }
        let head = git_ok(&worktree.path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
        return Ok(Snapshot { reference: None, head });
    }
    let head = git_ok(&worktree.project_root, &["rev-parse", "--verify", &format!("refs/heads/{}^{{commit}}", worktree.branch)])
        .unwrap_or_else(|_| worktree.base.clone());
    Ok(Snapshot { reference: None, head })
}

fn record_archived(state_dir: &Path, worktree: &Worktree, snapshot: &Snapshot) -> Result<(), String> {
    let (id, row) = (worktree.id.clone(), snapshot.clone());
    match crate::db::call(crate::db::path_in(state_dir), move |db| crate::db::worktrees::mark_archived(&db.conn, &id, &row)) {
        Some(Ok(())) => Ok(()),
        Some(Err(error)) => Err(format!("the worktree's row did not take the snapshot ({error})")),
        None => Err("Baaz's database is not available.".to_owned()),
    }
}

/// Save a worktree's uncommitted work under `key` without touching its
/// folder or row: the preserved ref's name, `None` when it is clean (its
/// commits are on its branch). A land saves first and archives only after
/// its commit (plan 101 F2). Blocks.
pub fn save(worktree: &Worktree, key: &str) -> Result<Option<String>, String> {
    snapshot_of(worktree, key).map(|snapshot| snapshot.reference)
}

/// Archive a worktree: [`preserve`] its work under `key`
/// (when it has any: a clean one keeps only its head, `snapshot_of`),
/// record the snapshot on its row (committed first), then unlock and
/// remove the folder. Its branch, port block and row stay, so [`restore`]
/// brings it back. Already archived: `Ok` with the row as it is. Blocks.
pub fn archive(state_dir: &Path, worktree: &Worktree, key: &str) -> Result<Worktree, String> {
    if worktree.snapshot.is_some() {
        return Ok(worktree.clone());
    }
    let snapshot = snapshot_of(worktree, key)?;
    record_archived(state_dir, worktree, &snapshot)?;
    forget(&worktree.path);
    run_teardown(state_dir, worktree);
    remove_folder(worktree)?;
    crate::baaz_log!("worktree: archived {} (branch {} kept)", worktree.path.display(), worktree.branch);
    Ok(Worktree { snapshot: Some(snapshot), ..worktree.clone() })
}

/// What [`restore`] made, and anything the person should be told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restored {
    /// The live worktree, at its folder (a fresh one when the old was taken).
    pub worktree: Worktree,
    /// Why the work was not put back as it was, when it was not: the
    /// branch moved on and the snapshot did not apply over it. The work
    /// stays at its preserved ref.
    pub note: Option<String>,
}

/// Unarchive a worktree: `git worktree add` its branch at its
/// old folder (a fresh name beside it when something is there now; a
/// branch deleted meanwhile is made again at the snapshot's head), put the
/// preserved work back — tracked changes unstaged, everything new
/// untracked — give it the ignored files its project declares again
/// (`give_declared`) and lock it. It
/// never runs setup itself. The app runs [`run_setup_once`] after it,
/// which does nothing while the row's stamp stands, and sets the worktree
/// up again when an archive's teardown cleared the stamp ([`run_teardown`]).
/// Blocks.
pub fn restore(state_dir: &Path, worktree: &Worktree) -> Result<Restored, String> {
    let Some(snapshot) = worktree.snapshot.clone() else {
        return Err(format!("{} is not archived.", worktree.path.display()));
    };
    let root = &worktree.project_root;
    logged("git worktree prune", &worktree.path, git_ok(root, &["worktree", "prune"]));
    let mut live = Worktree { snapshot: None, ..worktree.clone() };
    if live.path.exists() {
        let parent = live.path.parent().map(Path::to_path_buf).unwrap_or_default();
        let fresh = (0..8).map(|_| parent.join(fresh_name())).find(|path| !path.exists()).ok_or("No free worktree name.")?;
        crate::baaz_log!("worktree: {} is taken; restoring at {}", live.path.display(), fresh.display());
        live.name = fresh.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        live.path = fresh;
    }
    if let Some(parent) = live.path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let path = live.path.to_string_lossy().into_owned();
    let branch_ref = format!("refs/heads/{}", live.branch);
    if git_ok(root, &["rev-parse", "--verify", "--quiet", &branch_ref]).is_ok() {
        git_ok(root, &["worktree", "add", "--quiet", &path, &live.branch])?;
    } else {
        crate::baaz_log!("worktree: branch {} was deleted; making it again at {}", live.branch, snapshot.head);
        git_ok(root, &["worktree", "add", "--quiet", "-b", &live.branch, &path, &snapshot.head])?;
    }
    let note = match snapshot.reference.as_deref() {
        Some(reference) => put_back(&live, reference, &snapshot.head),
        None => None,
    };
    if let Err(error) = lock(&live, live.created_by_session.as_deref().unwrap_or("pending")) {
        crate::baaz_log!("worktree: relocking {} failed ({error})", live.path.display());
    }
    give_declared(root, &live.path);
    let (id, at) = (live.id.clone(), live.path.clone());
    match crate::db::call(crate::db::path_in(state_dir), move |db| crate::db::worktrees::mark_restored(&db.conn, &id, &at)) {
        Some(Ok(())) => {}
        Some(Err(error)) => crate::baaz_log!("worktree: the row of {} did not take the restore ({error})", live.path.display()),
        None => crate::baaz_log!("worktree: the database was away for the restore of {}", live.path.display()),
    }
    remember_env(&live);
    crate::baaz_log!("worktree: restored {} on {}", live.path.display(), live.branch);
    Ok(Restored { worktree: live, note })
}

/// Put the preserved tree at `reference` back into the fresh worktree
/// `live`, unstaged. When its branch is still at `head`, a two-tree
/// `read-tree -m -u` moves the files to the preserved tree exactly
/// (deletions and renames included) and `reset` puts the index back on the
/// branch, so edits read as unstaged and new files as untracked. When the
/// branch moved on, the snapshot's own changes are applied over it as a
/// patch; one that does not apply leaves the branch's files and says so.
fn put_back(live: &Worktree, reference: &str, head: &str) -> Option<String> {
    let dir = &live.path;
    let tip = git_ok(dir, &["rev-parse", "--verify", "HEAD^{commit}"]).unwrap_or_default();
    let commit = match git_ok(dir, &["rev-parse", "--verify", "--quiet", &format!("{reference}^{{commit}}")]) {
        Ok(commit) => commit,
        Err(_) => return Some(format!("The preserved changes ({reference}) are gone; the worktree is back on its branch.")),
    };
    if tip == head {
        let moved = git_ok(dir, &["read-tree", "-m", "-u", "HEAD", &commit]).and_then(|_| git_ok(dir, &["reset", "-q"]));
        return moved.err().map(|error| format!("The preserved changes did not come back ({error}); they are kept at {reference}."));
    }
    match apply_between(dir, &commit_parent(dir, &commit).unwrap_or_else(|| head.to_owned()), &commit, dir, false) {
        Ok(()) => None,
        Err(error) => {
            crate::baaz_log!("worktree: the snapshot of {} did not apply over the moved branch ({error})", dir.display());
            Some(format!("Its branch moved on and the preserved changes did not apply over it; they are kept at {reference}."))
        }
    }
}

fn commit_parent(dir: &Path, commit: &str) -> Option<String> {
    git_ok(dir, &["rev-parse", "--verify", "--quiet", &format!("{commit}^1")]).ok()
}

/// Apply the changes `from..to` (both commits, read in `objects_in`) to the
/// working tree at `into`, as uncommitted changes: written to a patch file
/// first (`diff --binary`, so bytes survive), `git apply --check` before
/// anything is written, then `git apply`. `check_only` stops after the
/// check. Run at the top of `into`'s repository, so every path applies.
fn apply_between(objects_in: &Path, from: &str, to: &str, into: &Path, check_only: bool) -> Result<(), String> {
    let patch = std::env::temp_dir().join(format!("baaz-worktree-{}.patch", uuid::Uuid::new_v4().simple()));
    let out = format!("--output={}", patch.to_string_lossy());
    let result = (|| {
        git_ok(objects_in, &["diff", "--binary", "--no-color", "--no-ext-diff", &out, from, to])?;
        if std::fs::metadata(&patch).map(|meta| meta.len() == 0).unwrap_or(true) {
            return Ok(());
        }
        let top = PathBuf::from(git_ok(into, &["rev-parse", "--show-toplevel"])?);
        let file = patch.to_string_lossy();
        git_ok(&top, &["apply", "--check", &file])?;
        if check_only {
            return Ok(());
        }
        git_ok(&top, &["apply", &file]).map(drop)
    })();
    let _ = std::fs::remove_file(&patch);
    result
}

/// "Move back to the project folder": hand the worktree's
/// changes — its branch's commits since [`Worktree::base`] and its
/// uncommitted work — to the project root as uncommitted changes, then
/// archive the worktree for good (preserved, folder removed, branch kept)
/// and drop its row, so the session runs in the root from here.
///
/// The work is preserved under `key` first (that never touches the
/// worktree), then the patch `base..snapshot` is checked against the root:
/// one that would not apply cleanly is refused with nothing written to
/// either folder. Blocks.
pub fn move_back(state_dir: &Path, worktree: &Worktree, key: &str) -> Result<(), String> {
    if worktree.snapshot.is_some() || !worktree.path.exists() {
        return Err("The worktree's folder is not there to move back from.".to_owned());
    }
    let snapshot = preserve(worktree, key)?;
    let reference = snapshot.reference.clone().unwrap_or_default();
    let commit = git_ok(&worktree.project_root, &["rev-parse", "--verify", &format!("{reference}^{{commit}}")])?;
    let root = &worktree.project_root;
    if let Err(error) = apply_between(root, &worktree.base, &commit, root, true) {
        crate::baaz_log!("worktree: moving {} back refused ({error})", worktree.path.display());
        return Err(format!(
            "The changes don't apply cleanly to the project folder ({error}). Nothing was changed; the session stays in its worktree."
        ));
    }
    apply_between(root, &worktree.base, &commit, root, false)
        .map_err(|error| format!("The changes did not apply to the project folder ({error})."))?;
    record_archived(state_dir, worktree, &snapshot)?;
    forget(&worktree.path);
    run_teardown(state_dir, worktree);
    remove_folder(worktree)?;
    let id = worktree.id.clone();
    logged_db("removing the row", &worktree.path, crate::db::call(crate::db::path_in(state_dir), move |db| crate::db::worktrees::delete(&db.conn, &id)));
    crate::baaz_log!(
        "worktree: moved {} back into {} (branch {} and {reference} kept)",
        worktree.path.display(),
        root.display(),
        worktree.branch
    );
    Ok(())
}

/// Run `work` while no other archive, restore or move back runs in this
/// process: an Undo pressed while its archive is still removing the folder
/// waits for it, then reads the archived row, rather than racing it.
pub fn one_at_a_time<T>(work: impl FnOnce() -> T) -> T {
    static LIFECYCLE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _held = LIFECYCLE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    work()
}

/// The worktree the session `(provider, id)` runs in (live or archived),
/// with the key its preserved ref is named by (the session row's uuid; the
/// bare id when there is no row). `folder` is the session's folder, read
/// when the row is not tied yet. Blocks.
pub fn for_session(state_dir: &Path, provider: &str, session_id: &str, folder: Option<&Path>) -> Option<(Worktree, String)> {
    let (provider, id, folder) = (provider.to_owned(), session_id.to_owned(), folder.map(Path::to_path_buf));
    crate::db::call(crate::db::path_in(state_dir), move |db| {
        let by_session = crate::db::worktrees::by_session(&db.conn, &provider, &id).ok().flatten();
        let worktree = by_session.or_else(|| {
            folder.as_deref().and_then(|folder| crate::db::worktrees::by_path(&db.conn, folder).ok().flatten())
        })?;
        let key = crate::db::worktrees::session_key(&db.conn, &provider, &id).ok().flatten().unwrap_or(id);
        Some((worktree, key))
    })
    .flatten()
}

#[cfg(test)]
mod tests;
