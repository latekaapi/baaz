//! A login-shell `PATH` for every provider child.
//!
//! A GUI launch (notably from the Dock) gets launchd's minimal `PATH`
//! (`/usr/bin:/bin:/usr/sbin:/sbin`), while the provider CLIs live in home
//! installs (`~/.local/bin`, nvm node dirs, Homebrew prefixes). Spawning a
//! resolved absolute path still fails then: a `#!/usr/bin/env node` shebang
//! re-searches the child's `PATH` for `node`. So every provider spawn sets
//! its `PATH` to [`child_path_for`] of the resolved program, built on the
//! [`login_path`] below.
//!
//! [`login_path`] is computed once: the user's `$SHELL` (fallback
//! `/bin/zsh`) runs as a login interactive shell printing `$PATH` between
//! unique markers (rc files may print noise around it), with stdin null and
//! a hard timeout. On failure or timeout it falls back to
//! `/usr/libexec/path_helper -s`, then the current `PATH`, with the
//! version-manager dirs (nvm) put first so a slow rc never flips the
//! person's terminal order to Homebrew's `node` (docs/90 4.9, F-064). The
//! known fallback install dirs are always appended, de-duplicated, order
//! preserved.
//!
//! Every provider child gets the same order (docs/90 4.9): the login dirs
//! first, the program's own directory only after them, so a provider whose
//! CLI lives in an nvm or Homebrew folder does not put that folder's tools
//! ahead of the person's order in its agent's shell.
//!
//! Tests bypass the shell with `BAAZ_LOGIN_PATH`: when set, its value is
//! used verbatim as the shell-derived portion instead of running a shell.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The env var that bypasses the shell: when set, its value is used
/// verbatim as the shell-derived portion of [`login_path`] (fallbacks are
/// still appended). Tests set this instead of running a login shell.
pub const LOGIN_PATH_ENV: &str = "BAAZ_LOGIN_PATH";

/// How long the login-shell probe may take before it is killed and the
/// fallbacks are used instead.
const SHELL_TIMEOUT: Duration = Duration::from_secs(3);

/// Markers around the `$PATH` print: shell rc files may print noise before
/// or after, so only what is between the markers counts.
const MARKER: &str = "__BAAZ_PATH__";

/// The shell script printing `$PATH` between [`MARKER`]s.
const SHELL_PROBE: &str = "printf '\n__BAAZ_PATH__%s__BAAZ_PATH__\n' \"$PATH\"";

/// The merged login-shell `PATH` value: shell (or its fallbacks) plus the
/// known install dirs, de-duplicated, order preserved. Computed once per
/// process.
pub fn login_path() -> &'static OsStr {
    cli_search().value.as_os_str()
}

static LOGIN_PATH: OnceLock<CliSearch> = OnceLock::new();

/// The login-shell directories and the known install locations appended to them.
pub struct CliSearch {
    shell: Vec<PathBuf>,
    fallback: Vec<PathBuf>,
    value: OsString,
}

impl CliSearch {
    /// Look for a provider on the captured shell path and then in known install locations.
    pub fn resolve(&self, name: &str, chosen: Option<(&Path, Found)>) -> Option<Resolution> {
        let explicit = chosen.is_some();
        locate(name, chosen, &self.shell, &self.fallback).or_else(|| {
            if explicit { return None; }
            let inherited = current_path_dirs();
            locate(name, None, &inherited, &[])
        })
    }
}

/// The search used by all providers for this process.
pub fn cli_search() -> &'static CliSearch { LOGIN_PATH.get_or_init(cli_search_uncached) }

/// A command Baaz runs itself — `git`, `gh`, a project's check through the
/// shell — with the tools the person's own terminal finds (F-348). Opened
/// from the Dock, Baaz inherits only the system's four folders, so `gh`,
/// `npm` and what a git hook calls were not there. The program is named by
/// its whole path: a bare name beside a changed `PATH` makes `Command` fork
/// rather than `posix_spawn`.
///
/// `git` is read on the UI's way in, so it never waits for the login shell:
/// until that has answered it goes by the inherited `PATH`.
///
/// Where git is not installed the command says so and fails: running Apple's
/// stand-in would put its "install the command line tools" window up on
/// every read (F-378, [`git_missing`]).
pub fn tool(name: &str) -> std::process::Command {
    if name == "git" {
        let mut command = git_for_user_action();
        command.args([
            "-c", "core.hooksPath=/dev/null", "-c", "commit.gpgSign=false",
            "-c", "log.showSignature=false", "-c", "maintenance.auto=false", "-c", "gc.auto=0",
        ]);
        command
    } else {
        tool_command(name)
    }
}

/// Explicit Git actions run the person's hooks. They
/// still have no pager, filesystem monitor, or external transport helper.
pub fn git_for_user_action() -> std::process::Command {
    let mut command = tool_command("git");
    command.args(["--no-pager", "-c", "core.fsmonitor=false", "-c", "protocol.ext.allow=never"]);
    command
}

/// Build a background command in its repository. Git supplies the effective
/// driver names, including worktree, system, global and conditional includes.
/// Fail closed if the settings cannot be read. Required filters retain their
/// failure semantics, so staging cannot silently substitute unfiltered bytes.
pub fn background_git(root: &Path, args: &[&str]) -> std::io::Result<std::process::Command> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut command = tool("git");
    command.current_dir(root);
    // Object and reference lookups do not run content conversions.
    let verb = args.first().copied().unwrap_or_default();
    let metadata_only = matches!(verb,
        "config" | "rev-parse" | "rev-list" | "ls-tree" | "symbolic-ref" | "merge-base" |
        "for-each-ref" | "show-ref" | "write-tree" | "commit-tree" | "update-ref" | "branch" | "remote"
    );
    // A machine without Git already has the diagnostic shell command above.
    if !metadata_only && command.get_program() != "/bin/sh" {
        let config = tool("git").current_dir(root).args(["config", "--includes", "--null", "--name-only",
            "--get-regexp", r"^(filter\..*\.(clean|smudge|process)|merge\..*\.driver)$"]).output()?;
        if !config.status.success() && config.status.code() != Some(1) {
            return Err(std::io::Error::other("cannot read Git driver configuration"));
        }
        for key in config.stdout.split(|b| *b == 0).filter(|key| !key.is_empty()) {
            // A -c argument splits on the first '='. Never reinterpret part
            // of a subsection name as the value of a different key.
            if key.contains(&b'=') {
                return Err(std::io::Error::other("cannot override this Git driver name"));
            }
            let mut setting = OsStr::from_bytes(key).to_owned();
            setting.push(if key.starts_with(b"merge.") { "=/usr/bin/false" } else { "=" });
            command.arg("-c").arg(setting);
        }
    }
    if matches!(verb, "diff" | "show" | "log") {
        command.arg(verb).args(["--no-ext-diff", "--no-textconv"]).args(&args[1..]);
    } else {
        command.args(args);
    }
    Ok(command)
}

fn tool_command(name: &str) -> std::process::Command {
    if name == "git" && git_missing() {
        let mut command = std::process::Command::new("/bin/sh");
        // What the caller adds after this is the script's own arguments,
        // which it does not read.
        command.args(["-c", "echo \"fatal: $0\" >&2; exit 127", GIT_MISSING]);
        return command;
    }
    if name == "git" && LOGIN_PATH.get().is_none() {
        return std::process::Command::new(name);
    }
    let program = if name.contains('/') { Some(PathBuf::from(name)) } else { find_program(name) };
    match program {
        Some(program) => {
            let mut command = std::process::Command::new(program);
            command.env("PATH", login_path());
            command
        }
        None => std::process::Command::new(name),
    }
}

/// What a git call answers on a Mac without git.
pub const GIT_MISSING: &str = "Git isn't installed on this Mac.";

/// Set by a capture that shows a Mac without git.
static GIT_MISSING_FOR_CAPTURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Make [`git_missing`] say yes for the rest of the process: a capture's aid.
pub fn pretend_git_is_missing() {
    GIT_MISSING_FOR_CAPTURE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether this Mac has no git: none on the `PATH` but `/usr/bin/git`, which
/// is only Apple's stand-in until the command line tools (or Xcode) are
/// installed. A few file reads, no process and no wait for the login shell,
/// and asked again each time, so an install is seen.
pub fn git_missing() -> bool {
    if GIT_MISSING_FOR_CAPTURE.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    let dirs = match LOGIN_PATH.get() {
        Some(path) => split_os_paths(&path.value),
        None => current_path_dirs(),
    };
    let developer = [
        PathBuf::from("/var/db/xcode_select_link"),
        PathBuf::from("/Library/Developer/CommandLineTools"),
        PathBuf::from("/Applications/Xcode.app/Contents/Developer"),
    ];
    git_missing_in(&dirs, &developer)
}

/// [`git_missing`] with the folders injected.
fn git_missing_in(dirs: &[PathBuf], developer: &[PathBuf]) -> bool {
    match find_program_in("git", dirs) {
        None => true,
        Some(git) if git == Path::new("/usr/bin/git") => !developer.iter().any(|root| root.join("usr/bin/git").is_file()),
        Some(_) => false,
    }
}

/// The same merge as [`login_path`], recomputed on every call so tests can
/// drive it with [`LOGIN_PATH_ENV`] without poisoning the cached value.
pub fn login_path_uncached() -> OsString { cli_search_uncached().value }

/// Fresh CLI search, for a caller working with a changed login environment.
pub fn cli_search_uncached() -> CliSearch {
    let shell = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/bin/zsh"));
    search_with(&shell, SHELL_TIMEOUT, Path::new("/usr/libexec/path_helper"))
}

/// The `PATH` value for a provider child spawning `program`: [`login_path`],
/// then the program's own directory when the login path lacks it (so a
/// node script still finds a `node` when the login path has none),
/// de-duplicated, order preserved. The same order for every provider
/// (docs/90 4.9): Codex's CLI in an nvm folder and Muse's in `~/.local/bin`
/// no longer put their own folder ahead of the person's order.
///
/// Nothing else about the child's environment is changed.
pub fn child_path_for(program: &Path) -> OsString {
    child_path_for_with(program, &split_login_path())
}

/// The merge behind [`child_path_for`], with the login dirs injected so
/// tests can drive it without touching the cached [`login_path`].
fn child_path_for_with(program: &Path, login_dirs: &[PathBuf]) -> OsString {
    child_path_value(login_dirs, program, &[])
}

/// Combine the child search directories, the executable's directory and
/// optional fallbacks, keeping the first occurrence of each directory.
pub fn child_path_value(current: &[PathBuf], program: &Path, fallback: &[PathBuf]) -> OsString {
    let parent = program.parent().filter(|path| !path.as_os_str().is_empty());
    let mut dirs = Vec::new();
    for dir in current.iter().map(PathBuf::as_path).chain(parent).chain(fallback.iter().map(PathBuf::as_path)) {
        if !dirs.iter().any(|kept| kept == dir) {
            dirs.push(dir.to_owned());
        }
    }
    join_dirs(&dirs)
}

/// Where a provider binary was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// An explicit environment variable.
    Env(&'static str),
    /// The file or directory set in Settings.
    PathYouSet,
    /// The executable search path.
    LoginPath,
    /// A known installation directory.
    KnownDir,
}

/// An installed CLI and the source of its location.
pub struct Resolution {
    /// The file to execute.
    pub path: PathBuf,
    /// Where it was found.
    pub how: Found,
}

/// Resolve a declared binary. An explicit file or directory is authoritative,
/// including when it names a missing installation.
pub fn locate(name: &str, chosen: Option<(&Path, Found)>, path: &[PathBuf], fallback: &[PathBuf]) -> Option<Resolution> {
    if let Some((entry, how)) = chosen.filter(|(entry, _)| !entry.as_os_str().is_empty()) {
        let path = if entry.is_dir() { entry.join(name) } else { entry.to_path_buf() };
        return path.is_file().then_some(Resolution { path, how });
    }
    if let Some(path) = find_program_in(name, path) {
        return Some(Resolution { path, how: Found::LoginPath });
    }
    find_program_in(name, fallback).map(|path| Resolution { path, how: Found::KnownDir })
}

/// Resolve a command supplied by the caller, preserving a path as written.
pub fn command_path(program: &Path, dirs: &[PathBuf]) -> Option<PathBuf> {
    if program.parent().is_some_and(|parent| !parent.as_os_str().is_empty()) {
        return program.is_file().then(|| program.to_owned());
    }
    dirs.iter().map(|dir| dir.join(program)).find(|path| path.is_file())
}

/// Find `name` on [`login_path`]: the first entry whose `<dir>/<name>` is
/// an existing file. The executable bit is deliberately not checked, matching
/// the resolvers this replaces.
pub fn find_program(name: &str) -> Option<PathBuf> {
    find_program_in(name, &split_login_path())
}

/// [`find_program`] against a freshly computed login `PATH`
/// ([`login_path_uncached`]): for tests that change `HOME` or
/// [`LOGIN_PATH_ENV`] after another test already filled the cache.
pub fn find_program_uncached(name: &str) -> Option<PathBuf> {
    let path = login_path_uncached();
    find_program_in(name, &std::env::split_paths(&path).collect::<Vec<_>>())
}

/// The search behind [`find_program`], with the dirs injected so tests can
/// drive it without touching the cached [`login_path`].
fn find_program_in(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().map(|dir| dir.join(name)).find(|candidate| candidate.is_file())
}

/// The merge behind [`login_path_uncached`], with the shell, timeout and
/// `path_helper` injected so tests can drive the timeout path fast.
#[cfg(test)]
fn compute_login_path_with(shell: &Path, timeout: Duration, path_helper: &Path) -> OsString {
    search_with(shell, timeout, path_helper).value
}

fn search_with(shell: &Path, timeout: Duration, path_helper: &Path) -> CliSearch {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    // docs/90 4.9: without the shell's own order, version managers come
    // before whatever the fallback lists first (Homebrew, usually).
    let base = match std::env::var_os(LOGIN_PATH_ENV) {
        Some(overridden) => split_os_paths(&overridden),
        None => match shell_path_dirs(shell, timeout) {
            Some(dirs) => dirs,
            None => {
                let rest = path_helper_dirs(path_helper).unwrap_or_else(current_path_dirs);
                nvm_bin_dirs(&home).into_iter().chain(rest).collect()
            }
        },
    };
    let fallback = fallback_dirs(&home);
    let mut merged: Vec<PathBuf> = Vec::new();
    for dir in base.iter().chain(&fallback) {
        if !merged.contains(dir) {
            merged.push(dir.clone());
        }
    }
    CliSearch { shell: base, fallback, value: join_dirs(&merged) }
}

/// Every `~/.nvm/versions/node/*/bin`, newest version first, then the fixed
/// fallback install dirs: version managers before Homebrew (docs/90 4.9).
/// Never empty-filtered: a dir that does not exist on this machine simply
/// never matches a lookup.
pub fn fallback_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = nvm_bin_dirs(home);
    dirs.extend([
        home.join(".local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        home.join(".claude/local"),
    ]);
    dirs
}

/// Every `$HOME/.nvm/versions/node/<version>/bin` that exists, newest
/// version first (numeric `major.minor.patch` descending; unparseable names
/// sort last, by name).
fn nvm_bin_dirs(home: &Path) -> Vec<PathBuf> {
    let root = home.join(".nvm/versions/node");
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut versions: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let bin = entry.path().join("bin");
        if bin.is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            versions.push((name, bin));
        }
    }
    versions.sort_by(|a, b| {
        match (version_key(&a.0), version_key(&b.0)) {
            (Some(a), Some(b)) => b.cmp(&a),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.0.cmp(&b.0),
        }
    });
    versions.into_iter().map(|(_, bin)| bin).collect()
}

/// The numeric sort key for an nvm version directory name (`v22.22.2`).
/// Returns `None` when no leading numeric component parses.
fn version_key(name: &str) -> Option<(u64, u64, u64)> {
    let name = name.strip_prefix('v').unwrap_or(name);
    let mut parts = name.split('.');
    let mut next = || match parts.next() {
        None | Some("") => Some(0),
        Some(part) => part.parse::<u64>().ok(),
    };
    Some((next()?, next()?, next()?))
}

/// Run `shell -ilc <probe>` with stdin null, waiting at most `timeout`
/// (the child is killed on expiry). Returns the `$PATH` dirs printed
/// between the markers, or `None` on any failure, timeout, or unparseable
/// output — rc noise outside the markers is ignored.
fn shell_path_dirs(shell: &Path, timeout: Duration) -> Option<Vec<PathBuf>> {
    let mut child = spawn_probe(shell)?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(true)) => {
                let mut output = Vec::new();
                if let Some(mut pipe) = child.stdout.take() {
                    use std::io::Read as _;
                    let _ = pipe.read_to_end(&mut output);
                }
                return parse_shell_output(&String::from_utf8_lossy(&output))
                    .map(|value| split_os_paths(OsStr::new(value)));
            }
            Ok(Some(false)) => return None,
            Ok(None) => {
                if Instant::now() >= deadline {
                    child.kill();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                child.kill();
                return None;
            }
        }
    }
}

/// The running probe shell: its pid (which is also its session and group
/// id) and the read end of its stdout. Dropping it unreaped kills the group.
struct ProbeChild {
    pid: libc::pid_t,
    stdout: Option<std::fs::File>,
    reaped: bool,
}

impl ProbeChild {
    /// `Some(true)` once it exited 0, `Some(false)` once it ended any other
    /// way, `None` while it runs.
    fn try_wait(&mut self) -> std::io::Result<Option<bool>> {
        if self.reaped {
            return Ok(Some(false));
        }
        let mut status = 0;
        // SAFETY: waits on our own child; `status` is a valid out-pointer.
        let rc = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
        match rc {
            0 => Ok(None),
            -1 => Err(std::io::Error::last_os_error()),
            _ => {
                self.reaped = true;
                Ok(Some(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0))
            }
        }
    }

    /// SIGKILL the whole session's group — whatever the rc files started
    /// goes with the shell — then reap the shell.
    fn kill(&mut self) {
        if self.reaped {
            return;
        }
        if let Ok(pid) = u32::try_from(self.pid) {
            kill_group(pid);
        }
        let mut status = 0;
        // SAFETY: plain syscalls on our own child.
        unsafe {
            libc::kill(self.pid, libc::SIGKILL);
            libc::waitpid(self.pid, &mut status, 0);
        }
        self.reaped = true;
    }
}

impl Drop for ProbeChild {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Start `shell -ilc <probe>` in a NEW SESSION, stdin and stderr on
/// `/dev/null`, stdout on a pipe.
///
/// Why a session (not just a process group): the probe shell leads its own
/// group, so a timeout kills whatever the rc files started along with the
/// shell (killing only the leader left a `sleep` orphaned); and it has no
/// controlling terminal, so an interactive shell run from a terminal launch
/// cannot be stopped by SIGTTOU/SIGTTIN for touching a tty whose foreground
/// group it is not in (a bare `process_group(0)` stopped it and every
/// terminal launch hit the timeout).
///
/// Why no `Command::pre_exec(setsid)`: it makes std fork Baaz, whose child
/// crashed in libSystem's at-fork handlers — see [`crate::session_spawn`].
fn spawn_probe(shell: &Path) -> Option<ProbeChild> {
    use crate::session_spawn::{spawn_in_new_session, FileAction};
    use std::os::fd::FromRawFd as _;

    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` holds two ints for `pipe` to fill; the fcntl calls take
    // the two fds it just returned.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return None;
        }
        // Close-on-exec in Baaz, so no other spawn inherits the pipe.
        libc::fcntl(fds[0], libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(fds[1], libc::F_SETFD, libc::FD_CLOEXEC);
    }
    let (read_end, write_end) = (fds[0], fds[1]);
    let spawned = spawn_in_new_session(
        shell.as_os_str(),
        &[OsString::from("-ilc"), OsString::from(SHELL_PROBE)],
        &std::env::vars_os().collect::<Vec<_>>(),
        &[
            FileAction::Open { fd: 0, path: OsString::from("/dev/null"), flags: libc::O_RDONLY },
            FileAction::Dup2 { from: write_end, to: 1 },
            FileAction::Open { fd: 2, path: OsString::from("/dev/null"), flags: libc::O_WRONLY },
        ],
    );
    // SAFETY: the write end is the child's now (or nobody's); ours closes.
    unsafe { libc::close(write_end) };
    let Ok(pid) = spawned else {
        // SAFETY: the read end is ours and unused.
        unsafe { libc::close(read_end) };
        return None;
    };
    // SAFETY: `read_end` is an open fd owned by nothing else.
    let stdout = unsafe { std::fs::File::from_raw_fd(read_end) };
    Some(ProbeChild { pid, stdout: Some(stdout), reaped: false })
}

/// SIGKILL every process in the group `pgid` (the probe shell leads its own
/// session and group, see [`shell_path_dirs`]).
fn kill_group(pgid: u32) {
    if let Ok(pgid) = libc::pid_t::try_from(pgid) {
        // SAFETY: a plain syscall on a group this module created.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

/// The `$PATH` printed between the [`MARKER`]s, ignoring any rc noise
/// before the first marker or after the second. `None` when the markers
/// are missing or the value between them is empty.
fn parse_shell_output(output: &str) -> Option<&str> {
    let (_, rest) = output.split_once(MARKER)?;
    let (value, _) = rest.split_once(MARKER)?;
    let value = value.trim();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// Parse `/usr/libexec/path_helper -s` output (`PATH="…"; export PATH; …`),
/// returning the quoted `PATH` value. `None` when the helper cannot run or
/// its output does not parse.
fn path_helper_dirs(path_helper: &Path) -> Option<Vec<PathBuf>> {
    let output = std::process::Command::new(path_helper).arg("-s").output().ok()?;
    if !output.status.success() {
        return None;
    }
    parse_path_helper_output(&String::from_utf8_lossy(&output.stdout))
        .map(|value| split_os_paths(OsStr::new(value)))
}

/// The `PATH="…"` value in `path_helper -s` output. `None` when absent.
fn parse_path_helper_output(output: &str) -> Option<&str> {
    for chunk in output.split(';') {
        let chunk = chunk.trim();
        if let Some(value) = chunk.strip_prefix("PATH=") {
            let value = value.trim().trim_matches('"').trim();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

/// The process's current `PATH`, split. Empty when unset.
fn current_path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH").map(|paths| split_os_paths(&paths)).unwrap_or_default()
}

/// [`login_path`] split into directories.
fn split_login_path() -> Vec<PathBuf> {
    split_os_paths(login_path())
}

/// Split one `PATH`-shaped value. Never fails: entries that do not parse
/// are dropped.
fn split_os_paths(value: &OsStr) -> Vec<PathBuf> {
    std::env::split_paths(value).collect()
}

/// Join dirs into a `PATH`-shaped value. Never fails.
fn join_dirs(dirs: &[PathBuf]) -> OsString {
    std::env::join_paths(dirs).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review finding: a timeout killed only the shell and left what its rc
    /// started running. The fake shell backgrounds a long `sleep`, records
    /// its pid and never prints the markers; after the timeout the sleep
    /// must be gone too.
    /// F-348: what Baaz runs itself carries the login `PATH`, and is named by
    /// its whole path once that is known.
    /// F-378: `/usr/bin/git` is there on every Mac, and is only a stand-in
    /// until Apple's tools are.
    #[test]
    fn apples_stand_in_is_not_git_until_the_tools_are_there() {
        let dir = std::env::temp_dir().join(format!("baaz-no-git-{}", std::process::id()));
        let (tools, own) = (dir.join("tools"), dir.join("own"));
        std::fs::create_dir_all(tools.join("usr/bin")).unwrap();
        std::fs::create_dir_all(&own).unwrap();
        let system = vec![PathBuf::from("/usr/bin")];
        assert!(git_missing_in(&system, std::slice::from_ref(&tools)), "only the stand-in");
        assert!(git_missing_in(&[dir.join("nowhere")], std::slice::from_ref(&tools)), "no git at all");
        std::fs::write(tools.join("usr/bin/git"), "").unwrap();
        assert!(!git_missing_in(&system, &[tools]), "the tools are in");
        std::fs::write(own.join("git"), "").unwrap();
        assert!(!git_missing_in(&[own, PathBuf::from("/usr/bin")], &[]), "a git of the person's own comes first");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_command_baaz_runs_itself_finds_what_a_terminal_finds() {
        let path_of = |command: &std::process::Command| {
            command.get_envs().find(|(key, _)| *key == "PATH").and_then(|(_, value)| value.map(OsStr::to_owned))
        };
        let shell = tool("/bin/sh");
        assert_eq!(path_of(&shell).as_deref(), Some(login_path()));
        let git = tool("git");
        assert!(Path::new(git.get_program()).is_absolute(), "{git:?}");
        assert_eq!(path_of(&git).as_deref(), Some(login_path()));
        assert_eq!(path_of(&tool("no-such-tool-anywhere")), None);
    }

    #[test]
    fn a_timeout_kills_what_the_rc_started() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("baaz-envpath-orphan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("sleep.pid");
        let shell = dir.join("fake-shell");
        std::fs::write(
            &shell,
            format!("#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n", pidfile.display()),
        )
        .unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        // 2.5 s, not less: macOS takes several hundred ms to first-exec a
        // freshly written script, and the rc must have run before the
        // timeout for there to be anything to orphan.
        assert_eq!(shell_path_dirs(&shell, Duration::from_millis(2500)), None);
        let pid = std::fs::read_to_string(&pidfile).unwrap().trim().to_owned();
        // `kill -0` succeeds only while the process exists.
        let mut alive = true;
        for _ in 0..50 {
            alive = std::process::Command::new("/bin/kill")
                .args(["-0", &pid])
                .stderr(std::process::Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false);
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!alive, "the rc's background sleep {pid} outlived the timeout");
    }

    /// Serialize the tests that mutate the process environment: the
    /// runner executes tests on threads sharing one environment.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "provider-env-path-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp dir");
        root
    }

    #[test]
    fn marker_parsing_ignores_rc_noise_before_and_after() {
        let output = "echo hello from .zshrc\nsome motd line\n__BAAZ_PATH__/a/bin:/b/bin__BAAZ_PATH__\nmesg: ttyname failed\n";
        assert_eq!(parse_shell_output(output), Some("/a/bin:/b/bin"));
    }

    #[test]
    fn marker_parsing_rejects_missing_or_empty_markers() {
        assert_eq!(parse_shell_output("no markers here"), None);
        assert_eq!(parse_shell_output("__BAAZ_PATH____BAAZ_PATH__"), None);
        assert_eq!(parse_shell_output("__BAAZ_PATH__   __BAAZ_PATH__"), None);
        assert_eq!(parse_shell_output("__BAAZ_PATH__/only-one"), None);
    }

    #[test]
    fn path_helper_output_parses_the_quoted_path() {
        let output = "PATH=\"/usr/bin:/bin:/usr/sbin:/sbin\"; export PATH;";
        assert_eq!(parse_path_helper_output(output), Some("/usr/bin:/bin:/usr/sbin:/sbin"));
        assert_eq!(parse_path_helper_output("nothing here"), None);
        assert_eq!(parse_path_helper_output("PATH=\"\"; export PATH;"), None);
    }

    /// The probe shell leads its own session with no controlling terminal
    /// (made by `posix_spawn` + `POSIX_SPAWN_SETSID`): its process group and
    /// session ID match its PID and opening its controlling terminal fails.
    /// Its stdin is /dev/null and its stdout reaches the parser.
    #[test]
    fn the_probe_shell_leads_its_own_session_without_a_terminal() {
        let dir = temp_root("session-shell");
        let shell = dir.join("session-sh");
        std::fs::write(
            &shell,
            r#"#!/usr/bin/env python3
import errno, os, sys
if os.read(0, 1) or os.getsid(0) != os.getpid():
    sys.exit(3)
try:
    terminal = os.open("/dev/tty", os.O_RDONLY)
except OSError as error:
    if error.errno != errno.ENXIO:
        raise
    tty = "??"
else:
    tty = os.ttyname(terminal)
    os.close(terminal)
print(f"__BAAZ_PATH__/{os.getpid()}:/{os.getpgrp()}:/{tty}__BAAZ_PATH__")
"#,
        )
        .expect("fake shell");
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = std::fs::metadata(&shell).expect("metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&shell, perms).expect("executable");
        }
        let dirs = shell_path_dirs(&shell, Duration::from_secs(10)).expect("the probe prints its markers");
        assert_eq!(dirs.len(), 3, "pid, group and tty: {dirs:?}");
        assert_eq!(dirs[0], dirs[1], "the shell leads its own group (and session)");
        assert_eq!(dirs[2], PathBuf::from("/??"), "the shell has no controlling terminal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hung_shell_falls_back_instead_of_hanging() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_root("slow-shell");
        let shell = dir.join("slow-sh");
        std::fs::write(&shell, "#!/bin/sh\nsleep 30\n").expect("fake shell");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = std::fs::metadata(&shell).expect("metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&shell, perms).expect("executable");
        }
        std::env::remove_var(LOGIN_PATH_ENV);
        let before = Instant::now();
        let value = compute_login_path_with(&shell, Duration::from_millis(200), &dir.join("no-helper"));
        // The fallback chain still answers: the current PATH plus the
        // install dirs, joined — never empty shell output, never a hang.
        assert!(before.elapsed() < Duration::from_secs(20), "the shell was killed on timeout");
        let text = value.to_string_lossy().into_owned();
        assert!(text.contains("/opt/homebrew/bin"), "fallbacks are appended: {text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_dedupes_keeping_first_order() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // A shell that can never run: the override below must win without
        // spawning anything.
        let no_shell = Path::new("/no/such/shell");
        std::env::set_var(LOGIN_PATH_ENV, "/a/bin:/b/bin:/a/bin");
        let value = compute_login_path_with(no_shell, Duration::from_millis(100), Path::new("/no/such/helper"));
        std::env::remove_var(LOGIN_PATH_ENV);
        let merged: Vec<PathBuf> = std::env::split_paths(&value).collect();
        let first_a = merged.iter().position(|dir| dir == &PathBuf::from("/a/bin")).expect("has /a/bin");
        assert_eq!(merged.iter().filter(|dir| *dir == &PathBuf::from("/a/bin")).count(), 1);
        assert!(merged[first_a + 1..].contains(&PathBuf::from("/b/bin")), "order kept: {merged:?}");
        // The fixed fallbacks land after the override's own entries.
        let homebrew = merged.iter().position(|dir| dir == &PathBuf::from("/opt/homebrew/bin"));
        assert!(homebrew.is_some_and(|index| index > first_a), "fallbacks appended: {merged:?}");
    }

    /// docs/90 4.9: Claude Code, Codex and Muse children get one PATH for
    /// one login order — each CLI's own folder (here `~/.local/bin`, an
    /// nvm folder, Homebrew) never jumps ahead of it — and a CLI folder the
    /// login path lacks still comes last.
    #[test]
    fn every_provider_child_gets_the_same_path() {
        let login = vec![PathBuf::from("/home/.local/bin"), PathBuf::from("/nvm/versions/node/v22.22.2/bin"), PathBuf::from("/opt/homebrew/bin")];
        let programs = ["/home/.local/bin/claude", "/nvm/versions/node/v22.22.2/bin/codex", "/home/.local/bin/muse", "/opt/homebrew/bin/codex"];
        let paths: Vec<OsString> = programs.iter().map(|program| child_path_for_with(Path::new(program), &login)).collect();
        for (program, path) in programs.iter().zip(&paths) {
            assert_eq!(path, &join_dirs(&login), "{program}");
        }
        let value = child_path_for_with(Path::new("/opt/muse/bin/muse"), &login);
        let dirs: Vec<PathBuf> = std::env::split_paths(&value).collect();
        assert_eq!(dirs.last(), Some(&PathBuf::from("/opt/muse/bin")), "after the login order: {dirs:?}");
        assert_eq!(dirs[..login.len()], login[..]);
    }

    /// docs/90 4.9 (F-064's second route): when the login shell does not
    /// answer, nvm's node comes before Homebrew's.
    #[test]
    fn a_failed_shell_keeps_nvm_before_homebrew() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let home = temp_root("fallback-order");
        std::fs::create_dir_all(home.join(".nvm/versions/node/v22.22.2/bin")).expect("nvm dir");
        let helper = home.join("path_helper");
        std::fs::write(&helper, "#!/bin/sh\necho 'PATH=\"/usr/local/bin:/opt/homebrew/bin:/usr/bin\"; export PATH;'\n").expect("helper");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).expect("executable");
        }
        let saved_home = std::env::var_os("HOME");
        std::env::set_var("HOME", &home);
        std::env::remove_var(LOGIN_PATH_ENV);
        let value = compute_login_path_with(Path::new("/no/such/shell"), Duration::from_millis(200), &helper);
        match saved_home {
            Some(saved) => std::env::set_var("HOME", saved),
            None => std::env::remove_var("HOME"),
        }
        let dirs: Vec<PathBuf> = std::env::split_paths(&value).collect();
        let nvm = dirs.iter().position(|dir| dir == &home.join(".nvm/versions/node/v22.22.2/bin")).expect("nvm listed");
        let brew = dirs.iter().position(|dir| dir == &PathBuf::from("/opt/homebrew/bin")).expect("homebrew listed");
        assert!(nvm < brew, "nvm first: {dirs:?}");
        assert!(dirs.contains(&PathBuf::from("/usr/bin")), "the helper's dirs still come: {dirs:?}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn child_path_keeps_the_programs_dir_once() {
        let login = vec![PathBuf::from("/a/bin"), PathBuf::from("/b/bin")];
        let program = PathBuf::from("/nvm/versions/node/v22.22.2/bin/codex");
        let value = child_path_for_with(&program, &login);
        let dirs: Vec<PathBuf> = std::env::split_paths(&value).collect();
        assert_eq!(dirs.last(), Some(&PathBuf::from("/nvm/versions/node/v22.22.2/bin")));
        assert!(dirs.contains(&PathBuf::from("/a/bin")));
        // The program dir appears exactly once even when the login path
        // already contains it.
        let login = vec![
            PathBuf::from("/nvm/versions/node/v22.22.2/bin"),
            PathBuf::from("/a/bin"),
        ];
        let value = child_path_for_with(&program, &login);
        let dirs: Vec<PathBuf> = std::env::split_paths(&value).collect();
        assert_eq!(
            dirs.iter().filter(|dir| *dir == &PathBuf::from("/nvm/versions/node/v22.22.2/bin")).count(),
            1
        );
        // A bare file name contributes no dir of its own.
        let value = child_path_for_with(Path::new("codex"), &login);
        let dirs: Vec<PathBuf> = std::env::split_paths(&value).collect();
        assert_eq!(dirs, login);
    }

    #[test]
    fn the_env_override_replaces_the_shell() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // A shell that would hang forever must never run while the
        // override is set.
        let dir = temp_root("override-shell");
        let shell = dir.join("slow-sh");
        std::fs::write(&shell, "#!/bin/sh\nsleep 30\n").expect("fake shell");
        std::env::set_var(LOGIN_PATH_ENV, "/override/bin");
        let value = compute_login_path_with(&shell, Duration::from_millis(100), &dir.join("no-helper"));
        let text = value.to_string_lossy().into_owned();
        assert!(text.starts_with("/override/bin"), "verbatim first: {text}");
        assert!(text.contains("/opt/homebrew/bin"), "fallbacks still appended: {text}");
        std::env::remove_var(LOGIN_PATH_ENV);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nvm_dirs_come_newest_first() {
        let home = temp_root("nvm-home");
        for version in ["v20.11.0", "v22.22.2", "v18.0.0"] {
            std::fs::create_dir_all(home.join(".nvm/versions/node").join(version).join("bin"))
                .expect("nvm dir");
        }
        let dirs = nvm_bin_dirs(&home);
        let names: Vec<String> = dirs
            .iter()
            .filter_map(|dir| dir.parent().and_then(|parent| parent.file_name()))
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["v22.22.2", "v20.11.0", "v18.0.0"]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn find_program_searches_the_login_path() {
        let dir = temp_root("find-bin");
        std::fs::write(dir.join("faketool"), b"fake").expect("seed binary");
        let dirs = vec![PathBuf::from("/nothing/here"), dir.clone()];
        assert_eq!(find_program_in("faketool", &dirs), Some(dir.join("faketool")));
        assert_eq!(find_program_in("no-such-tool", &dirs), None);
        assert_eq!(find_program_in("faketool", &[]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
