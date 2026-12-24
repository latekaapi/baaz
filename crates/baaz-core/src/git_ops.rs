//! Git and GitHub for the right pane's Changes screen (D6, docs/43 §2.6, §4;
//! docs/51 P1 #8).
//!
//! Reads: one `status --porcelain=v2 -z --branch --ignored=matching` and one
//! `diff HEAD --numstat -z`, started together, with `--no-optional-locks` so a
//! read never takes `.git/index.lock` from under the agent. A file's diff is
//! read only when its row opens ([`read_file_diff`]), never the whole tree.
//!
//! Writes, only on the person's click: commit exactly the ticked files (no
//! staging,; ticks) or amend them into an
//! unpushed HEAD, a new branch, fetch, pull (fast-forward only), push, and
//! `gh pr create`. Tests never reach `gh` (the
//! seam returns nothing under `cfg(test)`); git runs only in temp repos.

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::time::{Duration, Instant};

use aui_protocol::{ChangeKind, Diff, DiffKind, DiffLine, FileChange, Hunk};

/// How long a read may take before the pane gives up on it.
pub const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// A commit runs the project's hooks (clippy, tests): give it room.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(600);
/// The most of one command's output read.
const OUTPUT_CAP: usize = 4 * 1024 * 1024;
/// The cap of [`run_git_large`]: path lists of a change of any size a
/// person makes (plan 101 F2: 284 files overflowed nothing here, but a list
/// of tens of thousands would overflow [`OUTPUT_CAP`]).
const LARGE_OUTPUT_CAP: usize = 256 * 1024 * 1024;
/// Lines a file's diff shows before it is cut.
pub const DIFF_LINE_CAP: usize = 500;
/// Untracked files counted line by line, at most this many and this big.
const UNTRACKED_COUNT_CAP: usize = 200;
const UNTRACKED_BYTES_CAP: u64 = 1024 * 1024;

/// The working tree as the Changes screen shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GitTree {
    /// Every changed path against HEAD (index and worktree together), with
    /// `+N −M`, sorted by path.
    pub files: Vec<FileChange>,
    /// The checked-out branch (`HEAD` when detached).
    pub branch: String,
    /// The upstream (`origin/right-pane`), when one is set.
    pub upstream: Option<String>,
    /// Commits ahead of / behind the upstream.
    pub ahead: u32,
    pub behind: u32,
    /// Ignored paths git reports (`target/`, `.cargo/`): the Files tree
    /// draws them faint. Directories end in `/`.
    pub ignored: Vec<String>,
    /// Untracked paths (`??`): in `files` as added, but the Files tree marks
    /// them U, not A (docs/43 §2.4).
    pub untracked: Vec<String>,
    /// The commit HEAD names (empty before the first one).
    pub head: String,
    /// Each changed file as it stood on disk at this read: an edit that
    /// leaves every `+N −M` alone is still another tree (docs/90 10.7).
    /// Ordered, so two equal trees print alike (the pane hashes the print).
    pub contents: std::collections::BTreeMap<String, ContentStamp>,
}

/// A file's content as the filesystem tells it apart, without reading it:
/// any write moves the ctime, an atomic save the inode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentStamp {
    pub modified: (i64, i64),
    pub changed: (i64, i64),
    pub size: u64,
    pub inode: u64,
}

impl ContentStamp {
    /// `path` as it is now; `None` when nothing is there.
    pub fn read(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::symlink_metadata(path).ok()?;
        Some(Self { modified: (meta.mtime(), meta.mtime_nsec()), changed: (meta.ctime(), meta.ctime_nsec()), size: meta.size(), inode: meta.ino() })
    }
}

/// What a file's diff is a diff of: the same key reads the same body. Two
/// commits (or trees) for a checkpoint diff, HEAD against the file's content
/// on disk for the working tree's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffKey {
    Between { from: String, to: String },
    Working { head: String, change: ChangeKind, content: Option<ContentStamp> },
}

impl GitTree {
    /// Whether `path` is an untracked file.
    pub fn is_untracked(&self, path: &str) -> bool {
        self.untracked.iter().any(|u| u == path)
    }

    /// The change at `path`, if it changed.
    pub fn change(&self, path: &str) -> Option<&FileChange> {
        self.files.iter().find(|f| f.path == path)
    }

    /// What `path`'s diff against HEAD is of, as this tree was read; `None`
    /// when it is not changed.
    pub fn diff_key(&self, path: &str) -> Option<DiffKey> {
        let change = self.change(path)?.change;
        Some(DiffKey::Working { head: self.head.clone(), change, content: self.contents.get(path).copied() })
    }

    /// Whether `path` (root-relative, a directory without its slash) is
    /// ignored: itself, or under an ignored directory.
    pub fn is_ignored(&self, path: &str) -> bool {
        self.ignored.iter().any(|ig| match ig.strip_suffix('/') {
            Some(dir) => path == dir || path.starts_with(&format!("{dir}/")),
            None => path == ig,
        })
    }
}

/// One command started in the background, so several run at once.
pub struct Job {
    child: provider::runtime::run::Child,
    output: std::sync::mpsc::Receiver<GitOutput>,
}

/// Reap the child when a Git job is dropped. A child that's still running
/// is killed first. A finished job has already reaped its child.
impl Drop for Job {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Start `git <args>` in `root` without waiting. `stdin`, when given (a
/// commit message, a path list), is written and closed while the output is
/// read.
pub fn spawn(program: &str, root: &Path, args: &[&str], stdin: Option<&str>, merge_stderr: bool) -> Option<Job> {
    spawn_with_env(program, root, args, stdin, merge_stderr, &[])
}

/// [`spawn`] with `env` set on the child on top of the usual variables
/// (a temporary `GIT_INDEX_FILE`, a commit identity).
pub fn spawn_with_env(
    program: &str,
    root: &Path,
    args: &[&str],
    stdin: Option<&str>,
    merge_stderr: bool,
    env: &[(&str, &std::ffi::OsStr)],
) -> Option<Job> {
    spawn_with_input(program, root, args, stdin.map(str::as_bytes), merge_stderr, env)
}

fn spawn_with_input(
    program: &str,
    root: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    merge_stderr: bool,
    env: &[(&str, &std::ffi::OsStr)],
) -> Option<Job> {
    let mut command = if program == "git" {
        provider::env_path::background_git(root, args).ok()?
    } else {
        let mut command = provider::env_path::tool(program);
        command.args(args);
        command
    };
    command.envs(env.iter().copied());
    if program == "git" {
        command.env("GIT_OPTIONAL_LOCKS", "0");
    }
    spawn_command(command, root, stdin, merge_stderr)
}

fn spawn_command(command: std::process::Command, root: &Path, stdin: Option<&[u8]>, merge_stderr: bool) -> Option<Job> {
    spawn_command_capped(command, root, stdin, merge_stderr, OUTPUT_CAP)
}

fn spawn_command_capped(mut command: std::process::Command, root: &Path, stdin: Option<&[u8]>, merge_stderr: bool, cap: usize) -> Option<Job> {
    use provider::runtime::run::{self, Io, Stream};
    command
        .current_dir(root)
        // Never prompt for credentials or an editor from a background job.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("GH_PROMPT_DISABLED", "1");
    let io = Io::new(
        if stdin.is_some() { Stream::Piped } else { Stream::Null },
        Stream::Piped,
        if merge_stderr { Stream::Piped } else { Stream::Null },
    );
    let mut child = run::spawn(&command, io).ok()?;
    // Written on its own thread while the reader below drains stdout: a
    // command that answers as it reads (`check-ignore --stdin` fed every
    // path a `.worktreeinclude` matched) would otherwise fill its stdout
    // pipe while this thread is still blocked writing, and neither side
    // would ever move. The pipe closes when the writer is done.
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let bytes = text.to_owned();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        });
    }
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take();
    let (tx, output) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let err = stderr.map(|pipe| std::thread::spawn(move || read_output(pipe, OUTPUT_CAP).0));
        let (stdout, truncated) = read_output(stdout, cap);
        let stderr = err.and_then(|thread| thread.join().ok()).unwrap_or_default();
        let _ = tx.send(GitOutput { stdout, stderr, truncated });
    });
    Some(Job { child, output })
}

struct GitOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    truncated: bool,
}

fn read_output(mut pipe: impl std::io::Read, cap: usize) -> (Vec<u8>, bool) {
    let mut bytes = Vec::new();
    let read = (&mut pipe).take(cap as u64 + 1).read_to_end(&mut bytes);
    let overflow = bytes.len() > cap;
    bytes.truncate(cap);
    if overflow {
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
    }
    (bytes, overflow || read.is_err())
}

/// How a finished job ended.
pub struct Finished {
    pub ok: bool,
    pub text: String,
}

impl Job {
    /// Wait until `deadline`; a job still running then is killed.
    pub fn finish(self, deadline: Instant) -> Option<Finished> {
        let (ok, mut output) = self.finish_output(deadline)?;
        output.stdout.extend(output.stderr);
        Some(Finished { ok, text: String::from_utf8_lossy(&output.stdout).into_owned() })
    }

    fn finish_output(mut self, deadline: Instant) -> Option<(bool, GitOutput)> {
        let output = self.output.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok()?;
        loop {
            if let Some(status) = self.child.try_wait().ok()? {
                return Some((status.success(), output));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(5)));
        }
    }
}

/// Run a background Git command, returning stdout or a bounded error.
pub fn run_git(root: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
    run_git_bytes(root, args, timeout, None, &[])
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// [`run_git`] with `LARGE_OUTPUT_CAP`: for path lists that grow with
/// the size of a change (a land's paths, a folder's status).
pub fn run_git_large(root: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    let job = provider::env_path::background_git(root, args).ok().and_then(|mut command| {
        command.env("GIT_OPTIONAL_LOCKS", "0");
        spawn_command_capped(command, root, None, true, LARGE_OUTPUT_CAP)
    });
    finish_git(job, deadline).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Run Git with binary stdin, keeping stdout and stderr separate. Refuse
/// partial output so callers cannot replay a truncated patch or path list.
pub(crate) fn run_git_bytes(
    root: &Path,
    args: &[&str],
    timeout: Duration,
    input: Option<&[u8]>,
    env: &[(&str, &std::ffi::OsStr)],
) -> Result<Vec<u8>, String> {
    let deadline = Instant::now() + timeout;
    finish_git(spawn_with_input("git", root, args, input, true, env), deadline)
}

const NOT_STARTED: &str = "git could not start";
const TIMED_OUT: &str = "git timed out";

/// Whether [`run_git`]'s error `why` means git never answered (it did not
/// start or timed out), rather than that it answered with a failure (no such
/// commit, not an ancestor).
pub fn unanswered(why: &str) -> bool {
    why == NOT_STARTED || why == TIMED_OUT
}

fn finish_git(job: Option<Job>, deadline: Instant) -> Result<Vec<u8>, String> {
    let job = job.ok_or_else(|| NOT_STARTED.to_owned())?;
    let (ok, output) = job.finish_output(deadline).ok_or_else(|| TIMED_OUT.to_owned())?;
    if !ok {
        return Err(git_reason(&String::from_utf8_lossy(&output.stderr)));
    }
    if output.truncated {
        return Err("git output exceeded the read limit".into());
    }
    Ok(output.stdout)
}

/// Run an explicit user action with their Git hooks enabled.
pub(crate) fn run_user_git(root: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    finish_git(GitHooks::User.spawn(root, args, None), deadline)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Merge three files without changing any of them, preserving binary paths.
pub(crate) fn merge_file(now: &Path, base: &Path, other: &Path) -> Option<Vec<u8>> {
    let mut command = provider::env_path::tool("git");
    command.args(["merge-file", "-p", "--"]).args([now, base, other]).env("GIT_OPTIONAL_LOCKS", "0");
    let deadline = Instant::now() + WRITE_TIMEOUT;
    finish_git(spawn_command(command, now.parent()?, None, true), deadline).ok()
}

fn git_read(root: &Path, args: &[&str]) -> Option<Job> {
    crate::render_io::note_io();
    spawn("git", root, args, None, false)
}

/// One porcelain v2 record's kind from its `XY` columns.
fn kind_of(xy: &str) -> ChangeKind {
    if xy.contains('A') || xy.contains('?') {
        ChangeKind::Added
    } else if xy.contains('D') {
        ChangeKind::Deleted
    } else {
        ChangeKind::Modified
    }
}

/// Parse `status --porcelain=v2 -z --branch --ignored=matching` into the
/// tree, without counts. Records are NUL-separated; a rename's original path
/// follows its record as its own field.
pub fn parse_status_v2(raw: &str) -> GitTree {
    let mut tree = GitTree { branch: "HEAD".into(), ..GitTree::default() };
    let mut fields = raw.split('\0').peekable();
    while let Some(record) = fields.next() {
        if record.is_empty() {
            continue;
        }
        if let Some(header) = record.strip_prefix("# ") {
            if let Some(head) = header.strip_prefix("branch.head ") {
                tree.branch = if head == "(detached)" { "HEAD".into() } else { head.to_string() };
            } else if let Some(oid) = header.strip_prefix("branch.oid ") {
                tree.head = if oid == "(initial)" { String::new() } else { oid.to_string() };
            } else if let Some(up) = header.strip_prefix("branch.upstream ") {
                tree.upstream = Some(up.to_string());
            } else if let Some(ab) = header.strip_prefix("branch.ab ") {
                for part in ab.split_whitespace() {
                    if let Some(n) = part.strip_prefix('+') {
                        tree.ahead = n.parse().unwrap_or(0);
                    } else if let Some(n) = part.strip_prefix('-') {
                        tree.behind = n.parse().unwrap_or(0);
                    }
                }
            }
            continue;
        }
        let mut parts = record.splitn(2, ' ');
        let tag = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("");
        match tag {
            "1" => {
                // XY sub mH mI mW hH hI path
                let cols: Vec<&str> = rest.splitn(8, ' ').collect();
                if cols.len() == 8 {
                    tree.files.push(FileChange { path: cols[7].to_string(), change: kind_of(cols[0]), added: 0, removed: 0 });
                }
            }
            "2" => {
                // XY sub mH mI mW hH hI Xscore path, then the original path.
                let cols: Vec<&str> = rest.splitn(9, ' ').collect();
                if cols.len() == 9 {
                    tree.files.push(FileChange { path: cols[8].to_string(), change: ChangeKind::Modified, added: 0, removed: 0 });
                }
                let _ = fields.next();
            }
            "u" => {
                let cols: Vec<&str> = rest.splitn(10, ' ').collect();
                if cols.len() == 10 {
                    tree.files.push(FileChange { path: cols[9].to_string(), change: ChangeKind::Modified, added: 0, removed: 0 });
                }
            }
            "?" => {
                tree.files.push(FileChange { path: rest.to_string(), change: ChangeKind::Added, added: 0, removed: 0 });
                tree.untracked.push(rest.to_string());
            }
            "!" => tree.ignored.push(rest.to_string()),
            _ => {}
        }
    }
    tree.files.sort_by(|a, b| a.path.cmp(&b.path));
    tree
}

/// Parse `diff --numstat -z` into path → (added, removed). A rename's record
/// is `a\tb\t` followed by the old and new paths as their own fields.
pub fn parse_numstat_z(raw: &str) -> HashMap<String, (u32, u32)> {
    let mut counts = HashMap::new();
    let mut fields = raw.split('\0');
    while let Some(record) = fields.next() {
        let mut cols = record.splitn(3, '\t');
        let (Some(a), Some(r), Some(path)) = (cols.next(), cols.next(), cols.next()) else { continue };
        let path = if path.is_empty() {
            let _old = fields.next();
            fields.next().unwrap_or("").to_string()
        } else {
            path.to_string()
        };
        if path.is_empty() {
            continue;
        }
        counts.insert(path, (a.parse().unwrap_or(0), r.parse().unwrap_or(0)));
    }
    counts
}

/// Whether `bytes` read as binary: a NUL in the first 8 KB, as git decides.
fn binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|b| *b == 0)
}

/// Lines in a file, for an untracked file's `+N`. Big files count as 0, and
/// so do binary ones ([`binary`]), whose newlines mean nothing — a PNG read
/// as +2,475 live (2026-10-19).
fn count_lines(path: &Path) -> u32 {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= UNTRACKED_BYTES_CAP => std::fs::read(path)
            .map(|bytes| {
                if binary(&bytes) {
                    return 0;
                }
                let n = bytes.iter().filter(|b| **b == b'\n').count();
                (n + usize::from(!bytes.is_empty() && bytes.last() != Some(&b'\n'))) as u32
            })
            .unwrap_or(0),
        _ => 0,
    }
}

/// A file on disk as text, read no further than [`UNTRACKED_BYTES_CAP`]:
/// `None` when it cannot be read, is binary ([`binary`]) or is not UTF-8.
/// A longer file yields its whole lines up to the cap.
fn capped_text(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(UNTRACKED_BYTES_CAP + 1).read_to_end(&mut bytes).ok()?;
    if binary(&bytes) {
        return None;
    }
    if bytes.len() as u64 > UNTRACKED_BYTES_CAP {
        let end = bytes[..UNTRACKED_BYTES_CAP as usize].iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
        bytes.truncate(end);
    }
    String::from_utf8(bytes).ok()
}

/// Read the working tree for `root`: `None` when it is not a git checkout.
/// Two commands, started together.
pub fn read_tree(root: &Path) -> Option<GitTree> {
    let deadline = Instant::now() + READ_TIMEOUT;
    let status = git_read(root, &["status", "--porcelain=v2", "-z", "--branch", "--untracked-files=all", "--ignored=matching"]);
    let numstat = git_read(root, &["diff", "HEAD", "--numstat", "-z", "--no-color", "--no-ext-diff"]);
    let status = status?.finish(deadline)?;
    if !status.ok {
        return None;
    }
    let mut tree = parse_status_v2(&status.text);
    let counts = numstat.and_then(|j| j.finish(deadline)).filter(|f| f.ok).map(|f| parse_numstat_z(&f.text)).unwrap_or_default();
    let mut untracked = 0;
    for file in &mut tree.files {
        if let Some((a, r)) = counts.get(&file.path) {
            file.added = *a;
            file.removed = *r;
        } else if file.change == ChangeKind::Added && untracked < UNTRACKED_COUNT_CAP {
            untracked += 1;
            file.added = count_lines(&root.join(&file.path));
        }
    }
    // A body is read after this stamp, never before it: a drawn diff can be
    // newer than its key, never older.
    tree.contents = tree.files.iter().filter_map(|file| Some((file.path.clone(), ContentStamp::read(&root.join(&file.path))?))).collect();
    Some(tree)
}

/// The first of `drawn` (a path and what its diff was drawn of) that is no
/// longer what is on disk: "Commit" asks before it commits what nobody saw
/// (docs/90 10.7). A checkpoint diff's ends never move. Blocking.
pub fn moved_since(root: &Path, drawn: &[(String, DiffKey)]) -> Option<String> {
    let head = git_read(root, &["rev-parse", "--verify", "-q", "HEAD"])
        .and_then(|job| job.finish(Instant::now() + READ_TIMEOUT))
        .filter(|out| out.ok)
        .map(|out| out.text.trim().to_owned())
        .unwrap_or_default();
    drawn
        .iter()
        .find(|(path, key)| match key {
            DiffKey::Between { .. } => false,
            DiffKey::Working { head: at, content, .. } => *at != head || *content != ContentStamp::read(&root.join(path)),
        })
        .map(|(path, _)| path.clone())
}

/// One file's diff against HEAD, cut at [`DIFF_LINE_CAP`] lines. An
/// untracked file is all additions, read no further than the untracked
/// cap (`capped_text`). `None` when nothing can be read, or the file is
/// binary.
pub fn read_file_diff(root: &Path, change: &FileChange) -> Option<Diff> {
    if change.change == ChangeKind::Added {
        // Untracked (or added): the file is the diff. `diff HEAD` would show
        // a staged add too, but an untracked one shows nothing.
        let text = capped_text(&root.join(&change.path))?;
        let lines: Vec<&str> = text.lines().collect();
        let n = lines.len() as u32;
        let mut hunk = Hunk { header: format!("@@ -0,0 +1,{n} @@"), lines: Vec::new() };
        for (i, line) in lines.iter().take(DIFF_LINE_CAP).enumerate() {
            hunk.lines.push(DiffLine { kind: DiffKind::Add, old_no: None, new_no: Some(i as u32 + 1), text: line.to_string() });
        }
        return Some(Diff { path: change.path.clone(), hunks: vec![hunk], added: n, removed: 0 });
    }
    let deadline = Instant::now() + READ_TIMEOUT;
    let out = git_read(root, &["diff", "HEAD", "--no-color", "--no-ext-diff", "--unified=3", "--", &change.path])?.finish(deadline)?;
    if !out.ok {
        return None;
    }
    Some(parse_one_diff(&change.path, &out.text))
}

/// A single file's unified diff into hunks with line numbers, cut at
/// [`DIFF_LINE_CAP`] lines.
pub fn parse_one_diff(path: &str, raw: &str) -> Diff {
    let mut diff = Diff { path: path.to_string(), hunks: Vec::new(), added: 0, removed: 0 };
    let (mut old_no, mut new_no) = (0u32, 0u32);
    let mut shown = 0usize;
    for line in raw.lines() {
        if line.starts_with("@@") {
            let old = line.split_whitespace().find(|t| t.starts_with('-')).and_then(|t| t[1..].split(',').next()?.parse().ok()).unwrap_or(0);
            let new = line.split_whitespace().find(|t| t.starts_with('+')).and_then(|t| t[1..].split(',').next()?.parse().ok()).unwrap_or(0);
            old_no = old;
            new_no = new;
            diff.hunks.push(Hunk { header: line.to_string(), lines: Vec::new() });
            continue;
        }
        let Some(hunk) = diff.hunks.last_mut() else { continue };
        let (kind, text) = match line.chars().next() {
            Some('+') => (DiffKind::Add, &line[1..]),
            Some('-') => (DiffKind::Del, &line[1..]),
            Some(' ') => (DiffKind::Context, &line[1..]),
            _ => continue,
        };
        let (o, n) = match kind {
            DiffKind::Add => {
                diff.added += 1;
                new_no += 1;
                (None, Some(new_no - 1))
            }
            DiffKind::Del => {
                diff.removed += 1;
                old_no += 1;
                (Some(old_no - 1), None)
            }
            _ => {
                old_no += 1;
                new_no += 1;
                (Some(old_no - 1), Some(new_no - 1))
            }
        };
        if shown < DIFF_LINE_CAP {
            hunk.lines.push(DiffLine { kind, old_no: o, new_no: n, text: text.to_string() });
            shown += 1;
        }
    }
    diff
}

/// Lines `range` (1-based, end exclusive) of the file as it is on disk: an
/// unchanged run a diff row expands. Read line by line no further than the
/// range's end; none of a binary file (`binary`).
pub fn read_lines(root: &Path, path: &str, range: std::ops::Range<u32>) -> Vec<String> {
    use std::io::BufRead as _;
    let Ok(file) = std::fs::File::open(root.join(path)) else { return Vec::new() };
    let mut reader = std::io::BufReader::with_capacity(8192, file);
    if reader.fill_buf().map_or(true, binary) {
        return Vec::new();
    }
    reader.lines().skip(range.start.saturating_sub(1) as usize).take(range.end.saturating_sub(range.start) as usize).map_while(Result::ok).collect()
}

// ─────────────────────────────────────────────────────────────── writes

/// How a commit ended.
#[derive(Clone, Debug, PartialEq)]
pub enum CommitOutcome {
    /// Committed.
    Done,
    /// A pre-commit / commit-msg hook refused it: its output, first lines first.
    HookFailed(Vec<String>),
    /// Git refused for another reason (its message).
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GitHooks {
    User,
    Disabled,
}

impl GitHooks {
    fn run(self, root: &Path, args: &[&str], stdin: Option<&str>, deadline: Instant) -> Option<Finished> {
        self.spawn(root, args, stdin)?.finish(deadline)
    }

    fn spawn(self, root: &Path, args: &[&str], stdin: Option<&str>) -> Option<Job> {
        let mut command = match self {
            Self::User => {
                let mut command = provider::env_path::git_for_user_action();
                command.args(args);
                command
            }
            Self::Disabled => return spawn("git", root, args, stdin, true),
        };
        command.env("GIT_OPTIONAL_LOCKS", "0");
        spawn_command(command, root, stdin.map(str::as_bytes), true)
    }
}

/// Whether the repository runs a hook that can refuse a commit.
fn has_commit_hook(root: &Path) -> bool {
    let deadline = Instant::now() + READ_TIMEOUT;
    ["hooks/pre-commit", "hooks/commit-msg"].iter().any(|hook| {
        GitHooks::User.run(root, &["rev-parse", "--git-path", hook], None, deadline)
            .filter(|f| f.ok)
            .map(|f| root.join(f.text.trim()))
            .is_some_and(|p| p.is_file())
    })
}

/// Commit exactly `paths` with `message` (no staging
/// step in the UI). `git add -A -- <paths>` takes new, changed and deleted
/// files among them, and `git commit -F - -- <paths>` commits only those —
/// never anything else in the working tree or the index.
/// Blocking: run it off the UI thread.
pub fn commit_paths(root: &Path, message: &str, paths: &[String]) -> CommitOutcome {
    commit_paths_with(root, message, paths, GitHooks::User)
}

/// Commit for an agent, without invoking repository hooks.
pub fn commit_agent_paths(root: &Path, message: &str, paths: &[String]) -> CommitOutcome {
    commit_paths_with(root, message, paths, GitHooks::Disabled)
}

fn commit_paths_with(root: &Path, message: &str, paths: &[String], hooks: GitHooks) -> CommitOutcome {
    if paths.is_empty() {
        return CommitOutcome::Failed("Nothing to commit under this heading.".into());
    }
    let deadline = Instant::now() + WRITE_TIMEOUT;
    let with_paths = |head: &[&'static str]| -> Vec<String> {
        head.iter().map(|arg| (*arg).to_owned()).chain(std::iter::once("--".to_owned())).chain(paths.iter().cloned()).collect()
    };
    let add_args = with_paths(&["add", "-A"]);
    let add_args: Vec<&str> = add_args.iter().map(String::as_str).collect();
    let Some(add) = hooks.run(root, &add_args, None, deadline) else {
        return CommitOutcome::Failed("git add timed out".into());
    };
    if !add.ok {
        return CommitOutcome::Failed(first_line(&add.text));
    }
    let commit_args = with_paths(&["commit", "-F", "-"]);
    let commit_args: Vec<&str> = commit_args.iter().map(String::as_str).collect();
    let Some(out) = hooks.run(root, &commit_args, Some(message), deadline) else {
        return CommitOutcome::Failed("The commit timed out.".into());
    };
    if out.ok {
        return CommitOutcome::Done;
    }
    if hooks == GitHooks::User && has_commit_hook(root) && !out.text.contains("nothing to commit") {
        return CommitOutcome::HookFailed(out.text.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect());
    }
    CommitOutcome::Failed(first_line(&out.text))
}

fn first_line(text: &str) -> String {
    text.lines().find(|l| !l.trim().is_empty()).unwrap_or("git failed").trim().to_string()
}

/// Git's reason for a refusal: its first `fatal:` / `error:` line without
/// the prefix (a `hint:` block can come first), else its first line.
pub fn git_reason(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("fatal: ").or_else(|| l.strip_prefix("error: ")))
        .map(str::to_string)
        .unwrap_or_else(|| first_line(text))
}

/// A refused or timed-out write's reason, from `what` and the job.
fn write_result(job: Option<Finished>, what: &str) -> Result<(), String> {
    match job {
        Some(f) if f.ok => Ok(()),
        Some(f) => Err(git_reason(&f.text)),
        None => Err(format!("{what} timed out.")),
    }
}

/// A fetch or pull may wait on the network this long.
pub const NETWORK_TIMEOUT: Duration = Duration::from_secs(60);

/// New branch…: `git switch -c <name>` from where HEAD is,
/// the working tree's changes carried over. A name git refuses
/// (`check-ref-format --branch`) or one that exists is refused in git's
/// words and nothing changes. Blocking: run it off the UI thread.
pub fn create_branch(root: &Path, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("A branch needs a name.".into());
    }
    let deadline = Instant::now() + READ_TIMEOUT;
    write_result(GitHooks::User.run(root, &["check-ref-format", "--branch", name], None, deadline), "Checking the name")?;
    let deadline = Instant::now() + WRITE_TIMEOUT;
    write_result(GitHooks::User.run(root, &["switch", "-c", name], None, deadline), "Creating the branch")
}

/// Fetch: `git fetch --prune origin`, so `behind` is the remote's now.
pub fn fetch(root: &Path) -> Result<(), String> {
    let deadline = Instant::now() + NETWORK_TIMEOUT;
    write_result(GitHooks::User.run(root, &["fetch", "--prune", "origin"], None, deadline), "The fetch")
}

/// Pull, fast-forward only: `git pull --ff-only`. A branch that diverged,
/// or local changes the pull would overwrite, is refused by git with
/// nothing changed; its reason comes back.
pub fn pull_ff_only(root: &Path) -> Result<(), String> {
    let deadline = Instant::now() + NETWORK_TIMEOUT;
    write_result(GitHooks::User.run(root, &["pull", "--ff-only", "--no-rebase"], None, deadline), "The pull")
}

/// Whether "Amend last commit" may be offered: HEAD exists and no remote
/// branch holds it (`branch -r --contains HEAD` is empty) — a pushed
/// commit is never rewritten, even on a branch with no upstream that was
/// cut from a pushed one.
pub fn head_amendable(root: &Path) -> bool {
    let deadline = Instant::now() + READ_TIMEOUT;
    let head = git_read(root, &["rev-parse", "--verify", "--quiet", "HEAD"]);
    let remote = git_read(root, &["branch", "-r", "--contains", "HEAD", "--format=%(refname)"]);
    let has_head = head.and_then(|j| j.finish(deadline)).is_some_and(|f| f.ok);
    let on_remote = remote.and_then(|j| j.finish(deadline)).map(|f| !f.ok || !f.text.trim().is_empty());
    has_head && on_remote == Some(false)
}

/// The branch checked out in the working tree `dir` is in, read from its
/// `HEAD` file (no git process): `None` outside a repository or on a
/// detached `HEAD`.
pub fn head_branch(dir: &Path) -> Option<String> {
    let dot_git = dir.ancestors().map(|folder| folder.join(".git")).find(|dot_git| dot_git.exists())?;
    // A linked worktree's (or submodule's) `.git` is a file naming its git dir.
    let git_dir = if dot_git.is_file() {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let named = text.lines().find_map(|line| line.strip_prefix("gitdir:"))?.trim().to_owned();
        dot_git.parent()?.join(named)
    } else {
        dot_git
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    head.trim().strip_prefix("ref: refs/heads/").map(str::to_owned)
}

/// HEAD's whole message (what Amend starts from), `None` when unreadable.
pub fn head_message(root: &Path) -> Option<String> {
    let deadline = Instant::now() + READ_TIMEOUT;
    git_read(root, &["log", "-1", "--format=%B", "HEAD"]).and_then(|j| j.finish(deadline)).filter(|f| f.ok).map(|f| f.text.trim_end().to_string())
}

/// Whether `origin` is a remote here (Fetch and Pull are offered only then).
pub fn has_origin(root: &Path) -> bool {
    let deadline = Instant::now() + READ_TIMEOUT;
    git_read(root, &["remote"]).and_then(|j| j.finish(deadline)).filter(|f| f.ok).is_some_and(|f| f.text.lines().any(|l| l.trim() == "origin"))
}

/// Amend the last commit with `message`, taking exactly `paths` into it —
/// the same guarantee as [`commit_paths`]: `git add -A -- <paths>`, then
/// `git commit --amend --only -F - -- <paths>`, so HEAD's own change stays,
/// the listed paths join it, and nothing else in the tree or the index
/// does. No paths rewrites the message alone. The caller offers this only
/// while [`head_amendable`]; it is checked again here. Blocking.
pub fn amend_paths(root: &Path, message: &str, paths: &[String]) -> CommitOutcome {
    if !head_amendable(root) {
        return CommitOutcome::Failed("The last commit is on the remote: it is not rewritten.".into());
    }
    let deadline = Instant::now() + WRITE_TIMEOUT;
    if !paths.is_empty() {
        let add_args: Vec<&str> = ["add", "-A", "--"].into_iter().chain(paths.iter().map(String::as_str)).collect();
        let Some(add) = GitHooks::User.run(root, &add_args, None, deadline) else {
            return CommitOutcome::Failed("git add timed out".into());
        };
        if !add.ok {
            return CommitOutcome::Failed(first_line(&add.text));
        }
    }
    let args: Vec<&str> = ["commit", "--amend", "--only", "-F", "-", "--"].into_iter().chain(paths.iter().map(String::as_str)).collect();
    let Some(out) = GitHooks::User.run(root, &args, Some(message), deadline) else {
        return CommitOutcome::Failed("The commit timed out.".into());
    };
    if out.ok {
        return CommitOutcome::Done;
    }
    if has_commit_hook(root) {
        return CommitOutcome::HookFailed(out.text.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect());
    }
    CommitOutcome::Failed(git_reason(&out.text))
}

/// Push the branch, setting its upstream on `origin` the first time.
pub fn push(root: &Path, branch: &str, has_upstream: bool) -> Result<(), String> {
    push_with_hooks(root, branch, has_upstream, GitHooks::User)
}

/// An agent's push uses the background policy even after approval.
pub fn push_for_agent(root: &Path, branch: &str, has_upstream: bool) -> Result<(), String> {
    push_with_hooks(root, branch, has_upstream, GitHooks::Disabled)
}

fn push_with_hooks(root: &Path, branch: &str, has_upstream: bool, hooks: GitHooks) -> Result<(), String> {
    let deadline = Instant::now() + WRITE_TIMEOUT;
    let args: Vec<&str> = if has_upstream { vec!["push"] } else { vec!["push", "-u", "origin", branch] };
    match hooks.run(root, &args, None, deadline) {
        Some(f) if f.ok => Ok(()),
        Some(f) => Err(first_line(&f.text)),
        None => Err("The push timed out.".into()),
    }
}

/// The repository's default branch (`origin/HEAD`), else `main`.
pub fn default_branch(root: &Path) -> String {
    let deadline = Instant::now() + READ_TIMEOUT;
    git_read(root, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .and_then(|j| j.finish(deadline))
        .filter(|f| f.ok)
        .and_then(|f| f.text.trim().strip_prefix("origin/").map(str::to_string))
        .unwrap_or_else(|| "main".into())
}

/// The remote's branches, for the PR form's base picker.
pub fn remote_branches(root: &Path) -> Vec<String> {
    let deadline = Instant::now() + READ_TIMEOUT;
    git_read(root, &["branch", "-r", "--format=%(refname:short)"])
        .and_then(|j| j.finish(deadline))
        .filter(|f| f.ok)
        .map(|f| {
            f.text
                .lines()
                .filter_map(|l| l.trim().strip_prefix("origin/"))
                .filter(|b| *b != "HEAD")
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// What this branch adds over `base`, for the PR description draft: its
/// commits (subject, then body), newest first, at most 30, and `diff --stat`
/// against the merge base, at most 40 lines. Against `origin/<base>` when the
/// remote has it. Empty when git says nothing.
pub fn branch_summary(root: &Path, base: &str) -> (Vec<String>, Vec<String>) {
    let deadline = Instant::now() + READ_TIMEOUT;
    let remote = format!("origin/{base}");
    let has_remote = git_read(root, &["rev-parse", "--verify", "--quiet", &remote]).and_then(|j| j.finish(deadline)).is_some_and(|f| f.ok);
    let from = if has_remote { remote } else { base.to_string() };
    let range = format!("{from}..HEAD");
    let log = git_read(root, &["log", "--no-merges", "-n", "30", "--format=%s%n%b%x1e", &range]);
    let stat = git_read(root, &["diff", "--stat", "--no-color", &format!("{from}...HEAD")]);
    let commits = log
        .and_then(|j| j.finish(deadline))
        .filter(|f| f.ok)
        .map(|f| f.text.split('\u{1e}').map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect())
        .unwrap_or_default();
    let stat = stat
        .and_then(|j| j.finish(deadline))
        .filter(|f| f.ok)
        .map(|f| f.text.lines().take(40).map(str::to_string).collect())
        .unwrap_or_default();
    (commits, stat)
}

/// Commits on this branch the remote does not have, when no upstream is
/// set: against `origin/<default>`, or every one of them when `origin` has
/// no such branch yet (a repository just given its remote). None without an
/// `origin`.
pub fn unpushed_without_upstream(root: &Path, default: &str) -> u32 {
    let deadline = Instant::now() + READ_TIMEOUT;
    let count = |range: &str| {
        git_read(root, &["rev-list", "--count", range])
            .and_then(|j| j.finish(deadline))
            .filter(|f| f.ok)
            .and_then(|f| f.text.trim().parse().ok())
    };
    count(&format!("origin/{default}..HEAD")).or_else(|| has_origin(root).then(|| count("HEAD")).flatten()).unwrap_or(0)
}

// ─────────────────────────────────────────────────────────────── GitHub

/// A pull request's state, as `gh` reports it (the PR card's dot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    /// Open.
    Open,
    /// Draft.
    Draft,
    /// Merged.
    Merged,
    /// Closed.
    Closed,
}

/// The branch's pull request, as the PR card shows it: its state, its
/// checks and its review comments.
#[derive(Clone, Debug, PartialEq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: PrState,
    /// (passed, total, still running).
    pub checks: Option<(u32, u32, bool)>,
    /// The PR's head branch (`headRefName`); empty when gh did not say.
    pub branch: String,
    /// Every check, failing first, then running, passed, skipped.
    pub check_list: Vec<PrCheck>,
    /// Reviews with words (or asking for changes), top-level comments and
    /// line comments: a review asking for changes first, then by time.
    pub comments: Vec<PrComment>,
}

/// Where a check stands. The order is the card's: failing first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckState {
    Failing,
    Running,
    Passed,
    /// Neutral or skipped: counted as passed.
    Skipped,
}

/// One check of a PR: a check run or a commit status
/// (`statusCheckRollup`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrCheck {
    pub name: String,
    pub state: CheckState,
    /// gh's own word: the conclusion (`FAILURE`, `TIMED_OUT`, …), a
    /// status's state, or the run's status while it runs.
    pub conclusion: String,
    /// The check's page (`detailsUrl` / `targetUrl`); may be empty.
    pub link: String,
    /// A commit status's description, when gh gave one.
    pub summary: Option<String>,
}

/// What a review said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewVerdict {
    ChangesRequested,
    Approved,
    Commented,
}

/// Which kind of comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommentKind {
    /// A review's own words.
    Review(ReviewVerdict),
    /// A top-level comment on the PR.
    Comment,
    /// A comment on one line of a file: the new file's numbering, or the
    /// old one's (`old_side`) for a comment on a removed line.
    Line { path: String, line: u32, old_side: bool },
}

/// One review comment, as the PR card lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrComment {
    pub author: String,
    pub body: String,
    /// Its page; may be empty (gh gives reviews none).
    pub url: String,
    /// When it was written (RFC 3339, so it sorts as text).
    pub at: String,
    pub kind: CommentKind,
}

impl PullRequest {
    /// How many checks fail.
    pub fn failing(&self) -> u32 {
        self.check_list.iter().filter(|c| c.state == CheckState::Failing).count() as u32
    }

    /// What a sidebar row shows of it ([`RowPr`]).
    pub fn row(&self) -> RowPr {
        RowPr { number: self.number, state: self.state, failing: self.failing() }
    }
}

/// A PR as a session row shows it: its number, state and failing checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowPr {
    pub number: u64,
    pub state: PrState,
    pub failing: u32,
}

impl RowPr {
    /// `PR #12 open` / `draft` / `merged` / `closed`, or — while it is
    /// open or a draft and a check fails — `PR #12 · 1 check failing`.
    pub fn label(&self) -> String {
        let n = self.number;
        match self.state {
            PrState::Open | PrState::Draft if self.failing > 0 => {
                format!("PR #{n} · {} check{} failing", self.failing, if self.failing == 1 { "" } else { "s" })
            }
            PrState::Open => format!("PR #{n} open"),
            PrState::Draft => format!("PR #{n} draft"),
            PrState::Merged => format!("PR #{n} merged"),
            PrState::Closed => format!("PR #{n} closed"),
        }
    }
}

fn text_of(v: &serde_json::Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn login_of(v: &serde_json::Value, key: &str) -> String {
    v.get(key).and_then(|a| a.get("login")).and_then(|l| l.as_str()).unwrap_or("someone").to_string()
}

/// One `statusCheckRollup` item: a `CheckRun` (name, status, conclusion,
/// detailsUrl) or a `StatusContext` (context, state, targetUrl,
/// description).
fn parse_check(c: &serde_json::Value) -> PrCheck {
    let conclusion = text_of(c, "conclusion");
    let status = c.get("status").and_then(|x| x.as_str()).unwrap_or("COMPLETED");
    let context_state = text_of(c, "state");
    let is_status = c.get("context").is_some() || (!context_state.is_empty() && c.get("conclusion").is_none());
    let (state, word) = if is_status {
        let state = match context_state.as_str() {
            "SUCCESS" => CheckState::Passed,
            "PENDING" | "EXPECTED" => CheckState::Running,
            _ => CheckState::Failing,
        };
        (state, context_state.clone())
    } else if status != "COMPLETED" {
        (CheckState::Running, status.to_string())
    } else {
        let state = match conclusion.as_str() {
            "SUCCESS" => CheckState::Passed,
            "NEUTRAL" | "SKIPPED" => CheckState::Skipped,
            _ => CheckState::Failing,
        };
        (state, conclusion.clone())
    };
    let name = [text_of(c, "name"), text_of(c, "context")].into_iter().find(|n| !n.is_empty()).unwrap_or_else(|| "check".into());
    let link = [text_of(c, "detailsUrl"), text_of(c, "targetUrl"), text_of(c, "link")].into_iter().find(|n| !n.is_empty()).unwrap_or_default();
    let summary = c.get("description").and_then(|d| d.as_str()).map(str::trim).filter(|d| !d.is_empty()).map(str::to_string);
    PrCheck { name, state, conclusion: word, link, summary }
}

/// `gh pr view --json …` into a [`PullRequest`]: the checks from
/// `statusCheckRollup`, the reviews that say something (or ask for
/// changes) and the top-level comments. Line comments come from another
/// call ([`parse_line_comments`]).
pub fn parse_pr_view(raw: &str) -> Option<PullRequest> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let number = v.get("number")?.as_u64()?;
    let state = match (v.get("state").and_then(|s| s.as_str()), v.get("isDraft").and_then(|d| d.as_bool())) {
        (Some("MERGED"), _) => PrState::Merged,
        (Some("CLOSED"), _) => PrState::Closed,
        (_, Some(true)) => PrState::Draft,
        _ => PrState::Open,
    };
    let mut check_list: Vec<PrCheck> = v.get("statusCheckRollup").and_then(|r| r.as_array()).map(|a| a.iter().map(parse_check).collect()).unwrap_or_default();
    check_list.sort_by_key(|c| c.state);
    let checks = (!check_list.is_empty()).then(|| {
        let passed = check_list.iter().filter(|c| matches!(c.state, CheckState::Passed | CheckState::Skipped)).count() as u32;
        (passed, check_list.len() as u32, check_list.iter().any(|c| c.state == CheckState::Running))
    });
    let mut comments = Vec::new();
    for r in v.get("reviews").and_then(|r| r.as_array()).into_iter().flatten() {
        let verdict = match r.get("state").and_then(|s| s.as_str()) {
            Some("CHANGES_REQUESTED") => ReviewVerdict::ChangesRequested,
            Some("APPROVED") => ReviewVerdict::Approved,
            _ => ReviewVerdict::Commented,
        };
        let body = text_of(r, "body").trim().to_string();
        if body.is_empty() && verdict != ReviewVerdict::ChangesRequested {
            continue;
        }
        comments.push(PrComment { author: login_of(r, "author"), body, url: text_of(r, "url"), at: text_of(r, "submittedAt"), kind: CommentKind::Review(verdict) });
    }
    for c in v.get("comments").and_then(|r| r.as_array()).into_iter().flatten() {
        let body = text_of(c, "body").trim().to_string();
        if body.is_empty() || c.get("isMinimized").and_then(|m| m.as_bool()) == Some(true) {
            continue;
        }
        comments.push(PrComment { author: login_of(c, "author"), body, url: text_of(c, "url"), at: text_of(c, "createdAt"), kind: CommentKind::Comment });
    }
    let mut pr = PullRequest {
        number,
        title: text_of(&v, "title"),
        url: text_of(&v, "url"),
        state,
        checks,
        branch: text_of(&v, "headRefName"),
        check_list,
        comments,
    };
    sort_comments(&mut pr.comments);
    Some(pr)
}

/// A review asking for changes first, then the rest by time.
fn sort_comments(comments: &mut [PrComment]) {
    comments.sort_by(|a, b| {
        let asks = |c: &PrComment| !matches!(c.kind, CommentKind::Review(ReviewVerdict::ChangesRequested));
        (asks(a), &a.at).cmp(&(asks(b), &b.at))
    });
}

/// `gh api repos/{owner}/{repo}/pulls/<n>/comments` (the REST list) into
/// line comments: path, line (`line`, else `original_line` for an outdated
/// one), side, body, author and link.
pub fn parse_line_comments(raw: &str) -> Vec<PrComment> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(raw) else { return Vec::new() };
    items
        .iter()
        .filter_map(|c| {
            let path = c.get("path")?.as_str()?.to_string();
            let line = c.get("line").and_then(|l| l.as_u64()).or_else(|| c.get("original_line").and_then(|l| l.as_u64()))? as u32;
            let body = text_of(c, "body").trim().to_string();
            (!body.is_empty()).then(|| PrComment {
                author: login_of(c, "user"),
                body,
                url: text_of(c, "html_url"),
                at: text_of(c, "created_at"),
                kind: CommentKind::Line { path, line, old_side: c.get("side").and_then(|s| s.as_str()) == Some("LEFT") },
            })
        })
        .collect()
}

/// A view and its line comments together.
pub fn pr_with_line_comments(view: &str, line_comments: Option<&str>) -> Option<PullRequest> {
    let mut pr = parse_pr_view(view)?;
    if let Some(raw) = line_comments {
        pr.comments.extend(parse_line_comments(raw));
        sort_comments(&mut pr.comments);
    }
    Some(pr)
}

const PR_FIELDS: &str = "number,title,url,state,isDraft,statusCheckRollup,headRefName,reviews,comments";

/// The open (or last) PR for the checked-out branch, through `gh`: the
/// view, then its line comments. Never runs under test or in a capture.
pub fn pr_for_branch(root: &Path) -> Option<PullRequest> {
    if cfg!(any(test, feature = "test-support")) || crate::runtime::captures() {
        return None;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let out = spawn("gh", root, &["pr", "view", "--json", PR_FIELDS], None, false)?.finish(deadline)?;
    if !out.ok {
        return None;
    }
    let number = parse_pr_view(&out.text)?.number;
    let endpoint = format!("repos/{{owner}}/{{repo}}/pulls/{number}/comments?per_page=100");
    let deadline = Instant::now() + Duration::from_secs(10);
    let lines = spawn("gh", root, &["api", &endpoint], None, false).and_then(|j| j.finish(deadline)).filter(|f| f.ok).map(|f| f.text);
    pr_with_line_comments(&out.text, lines.as_deref())
}

// ──────────────────────────────────────────── fixing failing checks (8.1)

/// How much of a failed job's log goes to the agent: its last lines, where
/// the failure is.
pub const FAILED_LOG_LINES: usize = 200;

/// A GitHub Actions job's run and job ids, read from its check page
/// (`…/actions/runs/<run>/job/<job>`). Any other check (a commit status,
/// another CI) has none, and no log to fetch.
pub fn actions_job(link: &str) -> Option<(u64, u64)> {
    let rest = &link[link.find("/actions/runs/")? + "/actions/runs/".len()..];
    let (run, rest) = rest.split_once('/')?;
    let job = rest.strip_prefix("job/")?;
    let job = job.split(|c: char| !c.is_ascii_digit()).next()?;
    Some((run.parse().ok()?, job.parse().ok()?))
}

/// `gh run view --log-failed` as the agent reads it: each line without the
/// job and step columns and the timestamp gh puts first, the last
/// [`FAILED_LOG_LINES`] only (with a line saying how many went before),
/// and obvious secrets removed ([`crate::scrub`]).
pub fn trim_failed_log(raw: &str) -> String {
    let lines: Vec<&str> = raw
        .lines()
        .map(|line| {
            // `job<TAB>step<TAB>2026-…Z text`: keep the text.
            let text = line.rsplit('\t').next().unwrap_or(line);
            match text.split_once(' ') {
                Some((stamp, rest)) if stamp.len() >= 20 && stamp.ends_with('Z') && stamp.as_bytes()[4] == b'-' => rest,
                _ => text,
            }
        })
        .collect();
    let skip = lines.len().saturating_sub(FAILED_LOG_LINES);
    let mut out = String::new();
    if skip > 0 {
        out.push_str(&format!("[{skip} earlier lines not shown]\n"));
    }
    out.push_str(&lines[skip..].join("\n"));
    crate::scrub::scrub(&out)
}

/// The failed steps' log of one Actions job, through `gh run view --job
/// <id> --log-failed`, trimmed ([`trim_failed_log`]). Never runs under test
/// or in a capture; `None` when gh fails or says nothing.
pub fn failed_job_log(root: &Path, job: u64) -> Option<String> {
    if cfg!(any(test, feature = "test-support")) || crate::runtime::captures() {
        return None;
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let id = job.to_string();
    let out = spawn("gh", root, &["run", "view", "--job", &id, "--log-failed"], None, false)?.finish(deadline)?;
    (out.ok && !out.text.trim().is_empty()).then(|| trim_failed_log(&out.text))
}

/// A recorded `gh run view --log-failed` answer (the `failing` PR's `test`
/// job), for tests and the probe. Never a real call.
#[cfg(any(test, feature = "probe"))]
pub fn failed_log_fixture() -> &'static str {
    include_str!("../../../fixtures/gh/run-failed-log.txt")
}

/// The one message Fix failing checks sends: which checks failed, each
/// with its link and what gh said, then each Actions job's failed log
/// (`logs`, by job id; a job whose log could not be read says so), and the
/// ask: fix it and push.
pub fn fix_checks_message(pr: &PullRequest, logs: &[(u64, Option<String>)]) -> String {
    let failing: Vec<&PrCheck> = pr.check_list.iter().filter(|c| c.state == CheckState::Failing).collect();
    let mut out = format!(
        "{} on pull request #{} ({}) failed:\n",
        if failing.len() == 1 { "One check".to_owned() } else { format!("{} checks", failing.len()) },
        pr.number,
        pr.title
    );
    for check in &failing {
        out.push_str(&format!("\n- `{}` ({})", check.name, check.conclusion));
        if !check.link.is_empty() {
            out.push_str(&format!(" {}", check.link));
        }
        if let Some(summary) = &check.summary {
            out.push_str(&format!(": {summary}"));
        }
    }
    out.push('\n');
    for check in &failing {
        let Some((_, job)) = actions_job(&check.link) else { continue };
        match logs.iter().find(|(id, _)| *id == job).and_then(|(_, log)| log.as_deref()) {
            Some(log) => out.push_str(&format!("\nThe failed steps of `{}`:\n```\n{}\n```\n", check.name, log.trim_end())),
            None => out.push_str(&format!("\nThe log of `{}` could not be read; open its link.\n", check.name)),
        }
    }
    out.push_str("\nFind the cause, fix it, run the failing checks locally where you can, then commit and push to this branch.");
    out
}

/// A recorded `gh` answer by name, for tests and the probe's
/// `pr-fixture:`: `passing`, `failing` (with line
/// comments), `merged`, `closed`, `draft`. Never a real call.
#[cfg(any(test, feature = "probe"))]
pub fn pr_fixture(name: &str) -> Option<PullRequest> {
    let view = match name {
        "passing" => include_str!("../../../fixtures/gh/pr-passing.json"),
        "failing" => include_str!("../../../fixtures/gh/pr-failing.json"),
        "merged" => include_str!("../../../fixtures/gh/pr-merged.json"),
        "closed" => include_str!("../../../fixtures/gh/pr-closed.json"),
        "draft" => include_str!("../../../fixtures/gh/pr-draft.json"),
        _ => return None,
    };
    let lines = (name == "failing").then_some(include_str!("../../../fixtures/gh/pr-line-comments.json"));
    pr_with_line_comments(view, lines)
}

/// `gh pr create`, then the PR it made. Never runs under test.
pub fn create_pr(root: &Path, base: &str, head: &str, title: &str, body: &str, draft: bool) -> Result<PullRequest, String> {
    if cfg!(any(test, feature = "test-support")) {
        return Err("gh is not run under test".into());
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut args = vec!["pr", "create", "--base", base, "--head", head, "--title", title, "--body-file", "-"];
    if draft {
        args.push("--draft");
    }
    match spawn("gh", root, &args, Some(body), true).and_then(|j| j.finish(deadline)) {
        Some(f) if f.ok => pr_for_branch(root).ok_or_else(|| "The PR was created but could not be read back.".into()),
        Some(f) => Err(first_line(&f.text)),
        None => Err("gh pr create timed out.".into()),
    }
}

#[cfg(test)]
mod tests {

    /// 8.1: an Actions check's page names its run and job; any other
    /// check has none.
    #[test]
    fn an_actions_link_names_its_run_and_job() {
        assert_eq!(actions_job("https://github.com/acme/acme-web/actions/runs/101/job/202"), Some((101, 202)));
        assert_eq!(actions_job("https://github.com/acme/acme-web/actions/runs/101/job/202?pr=7"), Some((101, 202)));
        assert_eq!(actions_job("https://ci.example.com/acme-web/15/lint"), None);
        assert_eq!(actions_job("https://github.com/acme/acme-web/actions/runs/101"), None);
        assert_eq!(actions_job(""), None);
    }

    /// The recorded log: gh's job, step and time columns go, only the last
    /// 200 lines stay (with a line saying how many went), and the token in
    /// it is removed.
    #[test]
    fn a_failed_log_is_trimmed_and_scrubbed() {
        let raw = failed_log_fixture();
        assert!(raw.lines().count() > FAILED_LOG_LINES);
        let log = trim_failed_log(raw);
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), FAILED_LOG_LINES + 1);
        assert_eq!(lines[0], format!("[{} earlier lines not shown]", raw.lines().count() - FAILED_LOG_LINES));
        assert_eq!(*lines.last().unwrap(), "##[error]Process completed with exit code 1.");
        assert!(log.contains("Expected: \"acme-web\""));
        assert!(!log.contains("Run npm test\t") && !log.contains("2026-11-20T"), "columns and stamps go");
        assert!(!log.contains("npm_abcdef"), "the token is scrubbed");
        assert!(log.contains(crate::scrub::REMOVED));
        assert_eq!(trim_failed_log("short\nlog"), "short\nlog", "a short log keeps every line, no note");
    }

    /// The one message: each failing check with its link, the Actions
    /// job's log fenced, a job whose log could not be read said so, and
    /// the ask to fix and push. Running and passing checks are left out.
    #[test]
    fn the_fix_message_names_each_failure_and_carries_its_log() {
        let mut pr = pr_fixture("failing").expect("recorded");
        let log = trim_failed_log(failed_log_fixture());
        let text = fix_checks_message(&pr, &[(202, Some(log.clone()))]);
        assert!(text.starts_with(&format!("{} on pull request #{} ({}) failed:", 
            match pr.check_list.iter().filter(|c| c.state == CheckState::Failing).count() { 1 => "One check".to_owned(), n => format!("{n} checks") },
            pr.number, pr.title)), "{text}");
        assert!(text.contains("- `test` (FAILURE) https://github.com/acme/acme-web/actions/runs/101/job/202"));
        assert!(text.contains(&format!("The failed steps of `test`:\n```\n{}\n```", log.trim_end())));
        assert!(!text.contains("`build`") && !text.contains("- `lint` (")," passing and running checks stay out");
        assert!(text.ends_with("then commit and push to this branch."));
        let unread = fix_checks_message(&pr, &[(202, None)]);
        assert!(unread.contains("The log of `test` could not be read; open its link."));
        pr.check_list.retain(|c| c.state != CheckState::Failing || actions_job(&c.link).is_none());
        assert!(!fix_checks_message(&pr, &[]).contains("```"), "a check outside Actions has no log section");
    }

    /// A megabyte of input to a command that answers as it reads (as
    /// `check-ignore --stdin` does) finishes: the input is written while
    /// the output is drained, so neither side waits on a full pipe.
    #[test]
    fn job_deadline_applies_after_the_output_pipe_closes() {
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "exec 1>&-; exec /bin/sleep 1"]);
        let cwd = std::env::temp_dir();
        let job = spawn_command(command, &cwd, None, false).expect("start fixture");
        assert!(job.finish(Instant::now() + Duration::from_millis(100)).is_none(),
            "closed stdout must not turn a bounded wait into a blocking wait");
    }

    #[test]
    fn a_megabyte_of_stdin_to_an_echoing_command_finishes() {
        let dir = std::env::temp_dir();
        let input: String = "path/to/an/ignored/file.txt\n".repeat(1024 * 1024 / 28 + 1);
        let expected = input.len();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let finished = spawn("cat", &dir, &[], Some(&input), false)
                .and_then(|job| job.finish(Instant::now() + Duration::from_secs(20)));
            let _ = tx.send(finished.map(|f| (f.ok, f.text.len())));
        });
        let result = rx.recv_timeout(Duration::from_secs(30)).expect("spawn returned within 30 s, not stuck writing stdin");
        assert_eq!(result, Some((true, expected)), "cat echoed every byte and exited cleanly");
    }

    /// docs/90 1.7: `read_tree` on a folder that is not a checkout, 20
    /// times, leaves no `<defunct>` child of this process; a dropped job of
    /// a still-running command is killed and reaped.
    #[test]
    fn reads_leave_no_zombie_children() {
        const CHILD: &str = "BAAZ_TEST_REAP_CHILDREN";
        if std::env::var_os(CHILD).is_none() {
            // The child process owns only this test's jobs. Other concurrent tests
            // cannot change the result while their own children are being reaped.
            let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args(["--exact", "git_ops::tests::reads_leave_no_zombie_children", "--nocapture"])
                .env(CHILD, "1").output().expect("run isolated reaping test");
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "isolated reaping test: {} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        let dir = std::env::temp_dir().join(format!("baaz-no-zombies-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a plain folder");
        let zombies = || {
            // SAFETY: waitid inspects this process's own children without
            // blocking or reaping them; info is a writable output buffer.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe { libc::waitid(libc::P_ALL, 0, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
            if rc == -1 {
                assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
                return 0;
            }
            usize::from(info.si_pid != 0)
        };
        let before = zombies();
        assert_eq!(before, 0);
        for _ in 0..20 {
            assert!(read_tree(&dir).is_none(), "not a checkout");
        }
        let slow = spawn("sleep", &dir, &["30"], None, false).expect("sleep starts");
        drop(slow);
        // A leak remains waitable until reaped. Allow the existing settling window.
        let settle = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut left = zombies();
        while left > before && std::time::Instant::now() < settle {
            std::thread::sleep(std::time::Duration::from_millis(100));
            left = zombies();
        }
        assert!(left <= before, "no <defunct> child left behind: {left} now, {before} before");
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    #[test]
    fn status_v2_reads_branch_changes_untracked_and_ignored() {
        let raw = "# branch.oid abc\0# branch.head right-pane\0# branch.upstream origin/right-pane\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 aaa bbb crates/baaz/src/right.rs\0\
1 D. N... 100644 000000 000000 ccc 000 scripts/old_probe.py\0\
2 R. N... 100644 100644 100644 ddd eee R100 new name.rs\0old name.rs\0\
? crates/baaz/src/panes/mod.rs\0! target/\0! .cargo/\0";
        let t = parse_status_v2(raw);
        assert_eq!(t.branch, "right-pane");
        assert_eq!(t.upstream.as_deref(), Some("origin/right-pane"));
        assert_eq!((t.ahead, t.behind), (2, 1));
        let paths: Vec<_> = t.files.iter().map(|f| (f.path.as_str(), f.change)).collect();
        assert_eq!(
            paths,
            vec![
                ("crates/baaz/src/panes/mod.rs", ChangeKind::Added),
                ("crates/baaz/src/right.rs", ChangeKind::Modified),
                ("new name.rs", ChangeKind::Modified),
                ("scripts/old_probe.py", ChangeKind::Deleted),
            ]
        );
        assert!(t.is_ignored("target"));
        assert!(t.is_ignored("target/debug/baaz"));
        assert!(t.is_ignored(".cargo"));
        assert!(!t.is_ignored(".github"));
        assert!(t.is_untracked("crates/baaz/src/panes/mod.rs") && !t.is_untracked("crates/baaz/src/right.rs"));
    }

    #[test]
    fn branch_summary_reads_the_branch_commits_and_stat() {
        let dir = std::env::temp_dir().join(format!("baaz-branch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git").args(args).current_dir(&dir).env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@t").env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@t").output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        git(&["checkout", "-qb", "feature"]);
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "Add b", "-m", "Because b."]);
        let (commits, stat) = branch_summary(&dir, "main");
        assert_eq!(commits, vec!["Add b\nBecause b.".to_string()]);
        assert!(stat.iter().any(|l| l.contains("b.txt")), "{stat:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_untracked_files_count_no_lines() {
        let dir = std::env::temp_dir().join(format!("baaz-count-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree").unwrap();
        std::fs::write(dir.join("b.png"), b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\n\n\n").unwrap();
        assert_eq!(count_lines(&dir.join("a.txt")), 3);
        assert_eq!(count_lines(&dir.join("b.png")), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn numstat_z_reads_plain_and_renamed_records() {
        let raw = "148\t12\tcrates/baaz/src/right.rs\u{0}-\t-\tassets/icon.png\u{0}3\t1\t\u{0}old.rs\u{0}new.rs\u{0}";
        let c = parse_numstat_z(raw);
        assert_eq!(c["crates/baaz/src/right.rs"], (148, 12));
        assert_eq!(c["assets/icon.png"], (0, 0));
        assert_eq!(c["new.rs"], (3, 1));
    }

    #[test]
    fn a_unified_diff_numbers_its_lines() {
        let raw = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -10,3 +10,4 @@ fn x\n a\n-b\n+c\n+d\n e\n";
        let d = parse_one_diff("x", raw);
        assert_eq!(d.hunks.len(), 1);
        let nums: Vec<_> = d.hunks[0].lines.iter().map(|l| (l.kind, l.old_no, l.new_no)).collect();
        assert_eq!(
            nums,
            vec![
                (DiffKind::Context, Some(10), Some(10)),
                (DiffKind::Del, Some(11), None),
                (DiffKind::Add, None, Some(11)),
                (DiffKind::Add, None, Some(12)),
                (DiffKind::Context, Some(12), Some(13)),
            ]
        );
        assert_eq!((d.added, d.removed), (2, 1));
    }

    #[test]
    fn pr_view_json_reads_state_and_checks() {
        let raw = r#"{"number":128,"title":"Merge Diff and Git","url":"https://x/pull/128","state":"OPEN","isDraft":false,
            "statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"},{"status":"COMPLETED","conclusion":"SUCCESS"},
            {"status":"COMPLETED","conclusion":"NEUTRAL"},{"status":"IN_PROGRESS","conclusion":null}]}"#;
        let pr = parse_pr_view(raw).unwrap();
        assert_eq!(pr.number, 128);
        assert_eq!(pr.state, PrState::Open);
        assert_eq!(pr.checks, Some((3, 4, true)));
    }

    // every recorded `gh` answer (fixtures/gh, written in
    // the shape `gh pr view --json` and `gh api …/pulls/N/comments`
    // print) parses into what the card and the row show.

    #[test]
    fn a_pr_with_every_check_passing() {
        let pr = pr_fixture("passing").expect("parses");
        assert_eq!((pr.number, pr.state, pr.branch.as_str()), (12, PrState::Open, "fix-checkout"));
        // A skipped check and a commit status count as passed.
        assert_eq!(pr.checks, Some((4, 4, false)));
        assert_eq!(pr.failing(), 0);
        let coverage = pr.check_list.iter().find(|c| c.name == "ci/coverage").expect("the commit status is a check");
        assert_eq!((coverage.state, coverage.summary.as_deref(), coverage.link.as_str()), (CheckState::Passed, Some("Coverage 84%"), "https://coverage.example.com/acme-web/12"));
        assert_eq!(pr.check_list.iter().find(|c| c.name == "deploy-preview").map(|c| c.state), Some(CheckState::Skipped));
        // An approval with no words is not a comment.
        assert!(pr.comments.is_empty());
        assert_eq!(pr.row().label(), "PR #12 open");
    }

    #[test]
    fn a_failing_check_comes_first_and_a_running_one_spins() {
        let pr = parse_pr_view(include_str!("../../../fixtures/gh/pr-failing.json")).expect("parses");
        let order: Vec<(&str, CheckState, &str)> = pr.check_list.iter().map(|c| (c.name.as_str(), c.state, c.conclusion.as_str())).collect();
        assert_eq!(
            order,
            vec![("test", CheckState::Failing, "FAILURE"), ("lint", CheckState::Running, "IN_PROGRESS"), ("build", CheckState::Passed, "SUCCESS")]
        );
        assert_eq!(pr.check_list[0].link, "https://github.com/acme/acme-web/actions/runs/101/job/202");
        assert_eq!(pr.checks, Some((1, 3, true)));
        assert_eq!(pr.row().label(), "PR #12 · 1 check failing");
    }

    #[test]
    fn reviews_asking_for_changes_lead_the_comments() {
        let pr = parse_pr_view(include_str!("../../../fixtures/gh/pr-failing.json")).expect("parses");
        // The empty COMMENTED review says nothing and is left out.
        assert_eq!(pr.comments.len(), 2);
        assert_eq!(pr.comments[0].kind, CommentKind::Review(ReviewVerdict::ChangesRequested));
        assert_eq!(pr.comments[0].author, "ada");
        assert!(pr.comments[0].body.starts_with("The total still truncates"));
        assert_eq!((pr.comments[1].kind.clone(), pr.comments[1].author.as_str()), (CommentKind::Comment, "lin"));
        assert_eq!(pr.comments[1].url, "https://github.com/acme/acme-web/pull/12#issuecomment-1");
    }

    #[test]
    fn line_comments_name_their_file_line_and_side() {
        let lines = parse_line_comments(include_str!("../../../fixtures/gh/pr-line-comments.json"));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].kind, CommentKind::Line { path: "src/lib.rs".into(), line: 7, old_side: false });
        assert_eq!((lines[0].author.as_str(), lines[0].url.as_str()), ("ada", "https://github.com/acme/acme-web/pull/12#discussion_r9001"));
        // Outdated (`line` null): the original line, on the old side.
        assert_eq!(lines[1].kind, CommentKind::Line { path: "src/lib.rs".into(), line: 2, old_side: true });
        // Joined with the view: the review asking for changes still leads,
        // the rest by time.
        let pr = pr_fixture("failing").expect("parses");
        let kinds: Vec<&str> = pr.comments.iter().map(|c| match c.kind {
            CommentKind::Review(_) => "review",
            CommentKind::Comment => "comment",
            CommentKind::Line { .. } => "line",
        }).collect();
        assert_eq!(kinds, vec!["review", "line", "line", "comment"]);
        assert!(parse_line_comments("not json").is_empty());
    }

    #[test]
    fn a_merged_pr_and_a_closed_one() {
        let merged = pr_fixture("merged").expect("parses");
        assert_eq!((merged.state, merged.checks), (PrState::Merged, Some((2, 2, false))));
        assert_eq!(merged.row().label(), "PR #12 merged");
        let closed = pr_fixture("closed").expect("parses");
        assert_eq!((closed.state, closed.number, closed.checks), (PrState::Closed, 11, None));
        assert_eq!(closed.comments.len(), 1);
        assert_eq!(closed.row().label(), "PR #11 closed");
    }

    #[test]
    fn a_draft_with_a_failing_status() {
        let draft = pr_fixture("draft").expect("parses");
        assert_eq!((draft.state, draft.branch.as_str()), (PrState::Draft, "wip-router"));
        // A commit status in ERROR fails; one PENDING runs.
        assert_eq!(draft.check_list.iter().map(|c| (c.name.as_str(), c.state)).collect::<Vec<_>>(), vec![("ci/lint", CheckState::Failing), ("ci/build", CheckState::Running)]);
        assert_eq!(draft.check_list[0].summary.as_deref(), Some("2 lint errors"));
        assert_eq!(draft.row().label(), "PR #15 · 1 check failing");
        assert_eq!(RowPr { failing: 0, ..draft.row() }.label(), "PR #15 draft");
        assert_eq!(RowPr { failing: 2, ..draft.row() }.label(), "PR #15 · 2 checks failing");
        // Merged or closed, a failing check is no longer the news.
        assert_eq!(RowPr { number: 1, state: PrState::Merged, failing: 1 }.label(), "PR #1 merged");
    }

    #[test]
    fn gh_is_never_run_under_test() {
        assert!(pr_for_branch(Path::new(".")).is_none());
        assert!(create_pr(Path::new("."), "main", "x", "t", "b", true).is_err());
        assert!(pr_fixture("nope").is_none());
    }

    /// A temp directory removed on drop (no `tempfile` in this crate).
    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("baaz-git-ops-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Scratch(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch_repo() -> Scratch {
        let dir = Scratch::new("repo");
        let run = |args: &[&str]| {
            let ok = std::process::Command::new("git").current_dir(dir.path()).args(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().unwrap().success();
            assert!(ok, "git {args:?}");
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "build/\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "first"]);
        dir
    }

    #[test]
    fn head_branch_reads_the_folders_head_in_a_repo_a_subfolder_and_a_worktree() {
        // A-023: /status said "Branch: —" in a repository on main.
        let dir = scratch_repo();
        let root = dir.path();
        assert_eq!(head_branch(root).as_deref(), Some("main"));
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        assert_eq!(head_branch(&root.join("src/deep")).as_deref(), Some("main"), "a folder inside the repository");
        let run = |args: &[&str]| {
            let ok = std::process::Command::new("git").current_dir(root).args(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().unwrap().success();
            assert!(ok, "git {args:?}");
        };
        let linked = root.join("linked");
        run(&["worktree", "add", "-q", "-b", "baaz/s-1", linked.to_str().unwrap()]);
        assert_eq!(head_branch(&linked).as_deref(), Some("baaz/s-1"), "a linked worktree's own HEAD");
        run(&["checkout", "-q", "--detach"]);
        assert_eq!(head_branch(root), None, "detached: no branch");
        let plain = Scratch::new("plain");
        assert_eq!(head_branch(plain.path()), None, "not a repository");
    }

    #[test]
    fn a_real_tree_reads_counts_and_commits_everything() {
        let dir = scratch_repo();
        let root = dir.path();
        std::fs::write(root.join("a.txt"), "one\nTWO\nthree\n").unwrap();
        std::fs::write(root.join("b.txt"), "new\nfile\n").unwrap();
        std::fs::create_dir(root.join("build")).unwrap();
        std::fs::write(root.join("build/out"), "x").unwrap();
        let tree = read_tree(root).expect("a repo");
        assert_eq!(tree.branch, "main");
        let a = tree.change("a.txt").unwrap();
        assert_eq!((a.change, a.added, a.removed), (ChangeKind::Modified, 2, 1));
        let b = tree.change("b.txt").unwrap();
        assert_eq!((b.change, b.added), (ChangeKind::Added, 2));
        assert!(tree.is_ignored("build/out"));
        let diff = read_file_diff(root, a).unwrap();
        assert_eq!((diff.added, diff.removed), (2, 1));
        let all: Vec<String> = tree.files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(commit_paths(root, "Change a, add b\n\nBody.", &all), CommitOutcome::Done);
        assert!(read_tree(root).unwrap().files.is_empty(), "every listed file was committed");
    }

    /// An untracked file's diff reads at most the untracked cap: a file
    /// far over it shows its first lines and stops there, and a binary one
    /// (a NUL early on) shows no diff at all, as its `+N` already says.
    /// A row's quote context reads line by line up to its range, and none
    /// of a binary file.
    #[test]
    fn an_untracked_file_diff_is_bounded_and_skips_binary() {
        let dir = scratch_repo();
        let root = dir.path();
        // Three times the cap, one short line each.
        let line_bytes = 2u64;
        let total_lines = (3 * UNTRACKED_BYTES_CAP / line_bytes) as u32;
        std::fs::write(root.join("big.log"), "x\n".repeat(total_lines as usize)).unwrap();
        let mut binary = b"text first\n".to_vec();
        binary.extend_from_slice(&[0u8, 1, 2, b'\n']);
        binary.extend_from_slice(b"more text\n");
        std::fs::write(root.join("blob.bin"), &binary).unwrap();
        let big = FileChange { path: "big.log".into(), change: ChangeKind::Added, added: 0, removed: 0 };
        let diff = read_file_diff(root, &big).expect("the first lines of a big file still show");
        assert_eq!(diff.hunks[0].lines.len(), DIFF_LINE_CAP, "cut at the line cap");
        assert!(
            u64::from(diff.added) <= UNTRACKED_BYTES_CAP / line_bytes,
            "read no further than the cap: {} lines counted of {total_lines}",
            diff.added
        );
        let blob = FileChange { path: "blob.bin".into(), change: ChangeKind::Added, added: 0, removed: 0 };
        assert_eq!(read_file_diff(root, &blob), None, "a binary file has no line diff");
        assert!(read_lines(root, "blob.bin", 1..3).is_empty(), "nor quote context");
        let far = total_lines - 2;
        assert_eq!(read_lines(root, "big.log", far..far + 1), vec!["x".to_owned()], "context reads up to its range, wherever it is");
        assert_eq!(read_lines(root, "big.log", 1..3), vec!["x".to_owned(), "x".to_owned()]);
    }

    #[cfg(unix)]
    #[test]
    fn the_diff_reader_closes_a_stream_at_the_byte_cap() {
        use std::io::Write;
        let dir = Scratch::new("diff-stream");
        let pipe = dir.path().join("stream");
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        let producer = std::thread::spawn(move || {
            let mut stream = std::fs::File::create(pipe).unwrap();
            stream.write_all(&b"x\n".repeat(UNTRACKED_BYTES_CAP as usize * 2))
        });
        let change = FileChange { path: "stream".into(), change: ChangeKind::Added, added: 0, removed: 0 };
        let diff = read_file_diff(dir.path(), &change).expect("bounded text from the stream");
        assert_eq!(diff.hunks[0].lines.len(), DIFF_LINE_CAP);
        assert_eq!(producer.join().unwrap().expect_err("reader consumed the entire stream").kind(), std::io::ErrorKind::BrokenPipe);
    }

    /// Commit takes only the files it was given — another
    /// session's edit, a staged change elsewhere and a new file outside the
    /// set all stay uncommitted; a deletion and a new file in the set go in.
    #[test]
    fn commit_takes_only_the_listed_files() {
        let dir = scratch_repo();
        let root = dir.path();
        std::fs::write(root.join("a.txt"), "mine\n").unwrap();
        std::fs::write(root.join("mine-new.txt"), "new\n").unwrap();
        std::fs::write(root.join("theirs.txt"), "other session\n").unwrap();
        std::fs::remove_file(root.join(".gitignore")).unwrap();
        // Something someone staged by hand, outside the set.
        std::fs::write(root.join("staged.txt"), "staged\n").unwrap();
        let ok = std::process::Command::new("git").current_dir(root).args(["add", "staged.txt"]).status().unwrap().success();
        assert!(ok);
        let set = vec!["a.txt".to_owned(), "mine-new.txt".to_owned(), ".gitignore".to_owned()];
        assert_eq!(commit_paths(root, "Mine only", &set), CommitOutcome::Done);
        let left: Vec<String> = read_tree(root).unwrap().files.iter().map(|f| f.path.clone()).collect();
        assert!(left.contains(&"theirs.txt".to_owned()), "{left:?}");
        assert!(left.contains(&"staged.txt".to_owned()), "{left:?}");
        assert!(!left.iter().any(|p| set.contains(p)), "the set went in: {left:?}");
        assert_eq!(commit_paths(root, "x", &[]), CommitOutcome::Failed("Nothing to commit under this heading.".into()));
    }

    #[test]
    fn user_push_observes_the_repository_pre_push_hook() {
        use std::os::unix::fs::PermissionsExt as _;
        let repo = remote_repos();
        git_in(&repo.work, &["commit", "--allow-empty", "-qm", "local change"]);
        let hook = repo.work.join(".git/hooks/pre-push");
        std::fs::write(&hook, "#!/bin/sh\necho 'fixture hook refused' >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(hook, std::fs::Permissions::from_mode(0o700)).unwrap();
        let reason = push(&repo.work, "main", true).expect_err("the repository declined the push");
        assert!(reason.contains("fixture hook refused"), "{reason}");
    }

    #[test]
    fn background_git_masks_configured_filter_commands() {
        let repo = scratch_repo();
        let root = repo.path();
        git_in(root, &["config", "filter.Mixed.Case.clean", "cat"]);
        git_in(root, &["config", "filter.Mixed.Case.required", "true"]);
        std::fs::write(root.join(".gitattributes"), "*.filtered filter=Mixed.Case\n").unwrap();
        std::fs::write(root.join("example.filtered"), "fixture\n").unwrap();
        assert!(crate::checkpoints::write_tree(root).is_err(), "a required filter cannot be bypassed when snapshotting");
    }

    #[test]
    fn background_git_disables_repository_programs() {
        use std::os::unix::fs::PermissionsExt as _;
        let repo = scratch_repo();
        let root = repo.path();
        let hooks = root.join(".git/test-hooks");
        std::fs::create_dir(&hooks).unwrap();
        let probe = hooks.join("post-index-change");
        std::fs::write(&probe, "#!/bin/sh\n: > .git/program-ran\n").unwrap();
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o700)).unwrap();
        git_in(root, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
        git_in(root, &["config", "core.fsmonitor", probe.to_str().unwrap()]);
        git_in(root, &["config", "core.pager", probe.to_str().unwrap()]);
        let background = |args: &[&str]| {
            let result = spawn("git", root, args, None, true).unwrap().finish(Instant::now() + READ_TIMEOUT).unwrap();
            assert!(result.ok, "git {args:?}: {}", result.text);
            result.text.trim().to_owned()
        };
        assert_eq!(background(&["config", "--get", "core.fsmonitor"]), "false");
        assert_eq!(background(&["var", "GIT_PAGER"]), "cat");
        std::fs::write(root.join("a.txt"), "new contents\n").unwrap();
        background(&["status", "--porcelain"]);
        background(&["add", "--", "a.txt"]);
        assert_eq!(commit_agent_paths(root, "agent edit", &["a.txt".into()]), CommitOutcome::Done);
        assert!(!root.join(".git/program-ran").exists());
    }

    #[test]
    fn a_failing_hook_reports_its_output() {
        let dir = scratch_repo();
        let root = dir.path();
        let hook = root.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\necho 'error: unused variable'\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(root.join("a.txt"), "changed\n").unwrap();
        match commit_paths(root, "x", &["a.txt".to_owned()]) {
            CommitOutcome::HookFailed(lines) => assert!(lines.iter().any(|l| l.contains("unused variable")), "{lines:?}"),
            other => panic!("expected a hook failure, got {other:?}"),
        }
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A local bare `origin` with `main` pushed, a clone of it to work in
    /// (`work`, tracking `origin/main`) and a second clone (`other`) that
    /// stands for someone else pushing. Nothing touches the network.
    struct Remote {
        _dir: Scratch,
        work: std::path::PathBuf,
        other: std::path::PathBuf,
    }

    fn remote_repos() -> Remote {
        let dir = Scratch::new("remote");
        let (origin, work, other) = (dir.path().join("origin.git"), dir.path().join("work"), dir.path().join("other"));
        git_in(dir.path(), &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        git_in(dir.path(), &["clone", "-q", origin.to_str().unwrap(), "work"]);
        git_in(&work, &["config", "user.email", "t@example.com"]);
        git_in(&work, &["config", "user.name", "T"]);
        git_in(&work, &["switch", "-q", "-c", "main"]);
        std::fs::write(work.join("a.txt"), "one\n").unwrap();
        git_in(&work, &["add", "-A"]);
        git_in(&work, &["commit", "-q", "-m", "first"]);
        git_in(&work, &["push", "-q", "-u", "origin", "main"]);
        git_in(dir.path(), &["clone", "-q", origin.to_str().unwrap(), "other"]);
        git_in(&other, &["config", "user.email", "o@example.com"]);
        git_in(&other, &["config", "user.name", "O"]);
        Remote { _dir: dir, work, other }
    }

    /// docs/90 a repository just given an empty remote has every
    /// commit to push; one with no remote has none.
    #[test]
    fn a_repository_with_an_empty_remote_has_commits_to_push() {
        let dir = Scratch::new("empty-remote");
        let work = dir.path().join("work");
        git_in(dir.path(), &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        git_in(dir.path(), &["init", "-q", "-b", "main", "work"]);
        git_in(&work, &["config", "user.email", "t@example.com"]);
        git_in(&work, &["config", "user.name", "T"]);
        for name in ["a", "b"] {
            std::fs::write(work.join(name), name).unwrap();
            git_in(&work, &["add", "-A"]);
            git_in(&work, &["commit", "-q", "-m", name]);
        }
        assert_eq!(unpushed_without_upstream(&work, "main"), 0, "no remote, nothing to push to");
        git_in(&work, &["remote", "add", "origin", dir.path().join("origin.git").to_str().unwrap()]);
        assert_eq!(unpushed_without_upstream(&work, "main"), 2);
        git_in(&work, &["push", "-q", "origin", "main"]);
        assert_eq!(unpushed_without_upstream(&work, "main"), 0);
    }

    /// Someone else pushes a commit to `main` from the other clone.
    fn push_from_other(r: &Remote, file: &str) {
        std::fs::write(r.other.join(file), "theirs\n").unwrap();
        git_in(&r.other, &["add", "-A"]);
        git_in(&r.other, &["commit", "-q", "-m", "theirs"]);
        git_in(&r.other, &["push", "-q", "origin", "main"]);
    }

    #[test]
    fn a_new_branch_carries_the_changes_and_refuses_bad_or_taken_names() {
        let r = remote_repos();
        std::fs::write(r.work.join("a.txt"), "changed\n").unwrap();
        std::fs::write(r.work.join("new.txt"), "new\n").unwrap();
        let before = read_tree(&r.work).unwrap().files;
        let bad = create_branch(&r.work, "bad..name").unwrap_err();
        assert!(bad.contains("not a valid branch name"), "{bad}");
        let taken = create_branch(&r.work, "main").unwrap_err();
        assert!(taken.contains("already exists"), "{taken}");
        assert_eq!(read_tree(&r.work).unwrap().branch, "main", "a refusal changed nothing");
        create_branch(&r.work, "baaz/feature").unwrap();
        let after = read_tree(&r.work).unwrap();
        assert_eq!(after.branch, "baaz/feature");
        assert_eq!(after.upstream, None);
        assert_eq!(after.files, before, "the working tree came along");
        assert!(!head_amendable(&r.work), "HEAD is main's pushed commit: no amend on the new branch");
    }

    #[test]
    fn fetch_updates_behind_and_pull_fast_forwards() {
        let r = remote_repos();
        assert!(has_origin(&r.work));
        push_from_other(&r, "b.txt");
        assert_eq!(read_tree(&r.work).unwrap().behind, 0, "not fetched yet");
        fetch(&r.work).unwrap();
        assert_eq!(read_tree(&r.work).unwrap().behind, 1);
        // A local change elsewhere does not stop a fast-forward.
        std::fs::write(r.work.join("a.txt"), "mine\n").unwrap();
        pull_ff_only(&r.work).unwrap();
        let tree = read_tree(&r.work).unwrap();
        assert_eq!((tree.ahead, tree.behind), (0, 0));
        assert_eq!(std::fs::read_to_string(r.work.join("b.txt")).unwrap(), "theirs\n");
        assert_eq!(std::fs::read_to_string(r.work.join("a.txt")).unwrap(), "mine\n", "the local change stayed");
    }

    #[test]
    fn pull_refuses_a_diverged_branch_and_changes_nothing() {
        let r = remote_repos();
        push_from_other(&r, "b.txt");
        std::fs::write(r.work.join("c.txt"), "mine\n").unwrap();
        git_in(&r.work, &["add", "-A"]);
        git_in(&r.work, &["commit", "-q", "-m", "mine"]);
        std::fs::write(r.work.join("a.txt"), "edited\n").unwrap();
        fetch(&r.work).unwrap();
        let head = git_in(&r.work, &["rev-parse", "HEAD"]);
        let before = read_tree(&r.work).unwrap();
        assert_eq!((before.ahead, before.behind), (1, 1));
        let reason = pull_ff_only(&r.work).unwrap_err();
        assert!(!reason.is_empty() && !reason.starts_with("hint:"), "{reason}");
        assert_eq!(git_in(&r.work, &["rev-parse", "HEAD"]), head, "HEAD untouched");
        assert_eq!(read_tree(&r.work).unwrap(), before, "the working tree untouched");
        assert_eq!(std::fs::read_to_string(r.work.join("a.txt")).unwrap(), "edited\n");
    }

    #[test]
    fn pull_refuses_when_local_changes_are_in_the_way() {
        let r = remote_repos();
        // They change a.txt; the person has an uncommitted edit to it.
        std::fs::write(r.other.join("a.txt"), "theirs\n").unwrap();
        git_in(&r.other, &["commit", "-q", "-am", "theirs"]);
        git_in(&r.other, &["push", "-q", "origin", "main"]);
        fetch(&r.work).unwrap();
        std::fs::write(r.work.join("a.txt"), "mine\n").unwrap();
        let head = git_in(&r.work, &["rev-parse", "HEAD"]);
        assert!(pull_ff_only(&r.work).is_err());
        assert_eq!(git_in(&r.work, &["rev-parse", "HEAD"]), head);
        assert_eq!(std::fs::read_to_string(r.work.join("a.txt")).unwrap(), "mine\n");
    }

    #[test]
    fn amend_takes_only_the_ticked_paths_into_an_unpushed_head() {
        let r = remote_repos();
        assert!(!head_amendable(&r.work), "HEAD is pushed: never offered");
        assert!(matches!(amend_paths(&r.work, "x", &[]), CommitOutcome::Failed(_)), "and refused if asked");
        std::fs::write(r.work.join("b.txt"), "b\n").unwrap();
        git_in(&r.work, &["add", "-A"]);
        git_in(&r.work, &["commit", "-q", "-m", "Add b"]);
        assert!(head_amendable(&r.work), "ahead of the upstream");
        assert_eq!(head_message(&r.work).as_deref(), Some("Add b"));
        let parent = git_in(&r.work, &["rev-parse", "HEAD~1"]);
        std::fs::write(r.work.join("a.txt"), "ticked\n").unwrap();
        std::fs::write(r.work.join("c.txt"), "ticked new\n").unwrap();
        std::fs::write(r.work.join("d.txt"), "not ticked\n").unwrap();
        // Something staged by hand, outside the ticked set.
        std::fs::write(r.work.join("e.txt"), "staged\n").unwrap();
        git_in(&r.work, &["add", "e.txt"]);
        let ticked = vec!["a.txt".to_owned(), "c.txt".to_owned()];
        assert_eq!(amend_paths(&r.work, "Add b, change a\n\nBody.", &ticked), CommitOutcome::Done);
        assert_eq!(git_in(&r.work, &["rev-parse", "HEAD~1"]), parent, "HEAD was rewritten, not added to");
        assert_eq!(head_message(&r.work).as_deref(), Some("Add b, change a\n\nBody."));
        let in_head = git_in(&r.work, &["show", "--name-only", "--format=", "HEAD"]);
        let mut in_head: Vec<&str> = in_head.lines().collect();
        in_head.sort();
        assert_eq!(in_head, vec!["a.txt", "b.txt", "c.txt"], "HEAD's own change kept, the ticked paths joined it");
        let left: Vec<String> = read_tree(&r.work).unwrap().files.into_iter().map(|f| f.path).collect();
        assert_eq!(left, vec!["d.txt".to_owned(), "e.txt".to_owned()], "the rest stays uncommitted");
        // Pushed, it is not offered again.
        git_in(&r.work, &["push", "-q"]);
        assert!(!head_amendable(&r.work));
    }

    #[test]
    fn an_empty_repo_offers_no_amend_and_a_local_commit_does() {
        let dir = Scratch::new("empty");
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        assert!(!head_amendable(dir.path()), "no HEAD");
        assert!(!has_origin(dir.path()));
        let repo = scratch_repo();
        assert!(head_amendable(repo.path()), "a commit no remote holds");
    }

    #[test]
    fn git_reason_skips_hints() {
        assert_eq!(git_reason("hint: Diverging branches can't be fast-forwarded\nfatal: Not possible to fast-forward, aborting.\n"), "Not possible to fast-forward, aborting.");
        assert_eq!(git_reason("something odd\n"), "something odd");
    }

    #[test]
    fn a_folder_that_is_not_a_repo_reads_none() {
        let dir = Scratch::new("plain");
        assert!(read_tree(dir.path()).is_none());
    }
}
