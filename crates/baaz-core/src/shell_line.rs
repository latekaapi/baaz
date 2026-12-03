//! docs/90 10.4 (F-040): a `!` shell line Baaz runs itself.
//!
//! On a provider with no native session shell (Claude Code, Codex: `thread/shellCommand` exists, but probed live
//! its item never reaches the model, docs/90-evidence/10.4/probe.md) the person's `!command` runs here: in the
//! session's folder, through the person's login shell (`$SHELL -l -c`, the same environment a terminal tab gets),
//! in its own session and process group by the `posix_spawn` helper — never `pre_exec` (rule 5). Nothing reaches
//! the model until the person's next message, which carries the command and its output ([`note`]) in Claude
//! Code's own `<bash-input>` / `<bash-stdout>` / `<bash-stderr>` shape (D25: no model turn of its own).

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::time::{Duration, Instant};

/// The most output that goes to the agent, stdout and stderr together: the head and the tail are kept.
pub const OUTPUT_CAP: usize = 30 * 1024;

/// A line that has not finished by then is stopped (it and everything it started): a shell line is for a
/// quick look; a server belongs in a terminal tab.
pub const TIMEOUT: Duration = Duration::from_secs(120);

/// What one shell line did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShellRun {
    /// Standard output, lossily decoded.
    pub stdout: String,
    /// Standard error, lossily decoded.
    pub stderr: String,
    /// The exit status; `None` when it was killed (a signal, or the [`TIMEOUT`]).
    pub exit_code: Option<i32>,
    /// Stopped at the timeout.
    pub timed_out: bool,
    /// It never started: why.
    pub failed: Option<String>,
}

impl ShellRun {
    /// The lines the command card shows: stdout then stderr, then a closing line when it was stopped or failed.
    pub fn card_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        for text in [&self.stdout, &self.stderr] {
            lines.extend(text.lines().map(str::to_owned));
        }
        if let Some(reason) = &self.failed {
            lines.push(reason.clone());
        } else if self.timed_out {
            lines.push(format!("Stopped after {} s.", TIMEOUT.as_secs()));
        }
        lines
    }
}

/// The person's login shell: `$SHELL` when it is an absolute path, else zsh.
pub fn login_shell() -> OsString {
    std::env::var_os("SHELL").filter(|shell| Path::new(shell).is_absolute()).unwrap_or_else(|| OsString::from("/bin/zsh"))
}

/// `command` with `path` as its `PATH`, set after the login files ran
/// (F-348): those rebuild it without what `.zshrc` adds — nvm's `node`,
/// for one — while a terminal tab has it. As it was when a folder's name
/// would need quoting inside the quotes.
pub fn with_path(command: &str, path: &OsStr) -> String {
    match path.to_str().filter(|path| !path.is_empty() && !path.contains('\'')) {
        Some(path) => format!("export PATH='{path}'; {command}"),
        None => command.to_owned(),
    }
}

/// Run `command` in `cwd` through `shell -l -c` with `env`, stopping it after `timeout`. Blocks: call it off the
/// UI thread.
pub fn run(shell: &OsStr, command: &str, cwd: &Path, env: &[(OsString, OsString)], timeout: Duration) -> ShellRun {
    use provider::session_spawn::{spawn_in_new_session, FileAction};
    let dir = std::env::temp_dir();
    let stamp = format!("{}-{}", std::process::id(), uuid::Uuid::new_v4().simple());
    let out_path = dir.join(format!("baaz-shell-{stamp}.out"));
    let err_path = dir.join(format!("baaz-shell-{stamp}.err"));
    let write = libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC;
    let spawned = spawn_in_new_session(
        shell,
        &[OsString::from("-l"), OsString::from("-c"), OsString::from(command)],
        env,
        &[
            FileAction::Open { fd: 0, path: OsString::from("/dev/null"), flags: libc::O_RDONLY },
            FileAction::Open { fd: 1, path: out_path.as_os_str().to_owned(), flags: write },
            FileAction::Open { fd: 2, path: err_path.as_os_str().to_owned(), flags: write },
            FileAction::Chdir(cwd.as_os_str().to_owned()),
        ],
    );
    let pid = match spawned {
        Ok(pid) => pid,
        Err(error) => return ShellRun { failed: Some(format!("The shell did not start ({error}).")), ..Default::default() },
    };
    let deadline = Instant::now() + timeout;
    let mut run = ShellRun::default();
    loop {
        let mut status = 0;
        // SAFETY: waits on our own child, without blocking.
        let reaped = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if reaped == pid {
            run.exit_code = libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status));
            break;
        }
        if reaped < 0 {
            run.failed = Some("The shell could not be waited on.".to_owned());
            break;
        }
        if Instant::now() >= deadline {
            run.timed_out = true;
            // SAFETY: the line leads its own group (`POSIX_SPAWN_SETSID`): this stops it and everything it
            // started, then reaps it.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
                libc::waitpid(pid, &mut status, 0);
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let read = |path: &Path| std::fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default();
    run.stdout = read(&out_path);
    run.stderr = read(&err_path);
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_file(&err_path);
    run
}

/// `text` within `cap` bytes: whole, or its head and tail around a line saying how much was cut.
pub fn cap(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_owned();
    }
    let half = cap / 2;
    let mut head = half;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - half;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}\n[… {} bytes cut …]\n{}", &text[..head], tail - head, &text[tail..])
}

/// What the agent is told with the person's next message: the line and its output, at most [`OUTPUT_CAP`]
/// bytes of output in all (stderr keeps up to a quarter of it), in Claude Code's own shape.
pub fn note(command: &str, run: &ShellRun) -> String {
    let stderr = cap(&run.stderr, OUTPUT_CAP / 4);
    let stdout = cap(&run.stdout, OUTPUT_CAP - stderr.len());
    let mut text = format!(
        "The person ran this shell command on their Mac (for you to see, not a request):\n\
         <bash-input>{command}</bash-input>\n<bash-stdout>{stdout}</bash-stdout><bash-stderr>{stderr}</bash-stderr>"
    );
    match (&run.failed, run.timed_out, run.exit_code) {
        (Some(reason), _, _) => text.push_str(&format!("\n{reason}")),
        (None, true, _) => text.push_str(&format!("\nIt was stopped after {} s.", TIMEOUT.as_secs())),
        (None, false, Some(code)) if code != 0 => text.push_str(&format!("\nExit code {code}.")),
        (None, false, None) => text.push_str("\nIt was killed by a signal."),
        _ => {}
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder under the system temp dir, removed by the caller's test end.
    fn folder() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("baaz-shell-test-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sh(command: &str, cwd: &Path, timeout: Duration) -> ShellRun {
        // `/bin/sh -l` reads only /etc/profile: the test never depends on the person's dotfiles.
        run(OsStr::new("/bin/sh"), command, cwd, &std::env::vars_os().collect::<Vec<_>>(), timeout)
    }

    /// F-348: a line finds the tools a terminal tab finds, whatever the login
    /// files made of `PATH`.
    #[test]
    fn a_line_runs_with_the_path_it_is_given() {
        let dir = folder();
        let line = with_path("echo \"$PATH\"", OsStr::new("/nvm/bin:/a folder/bin:/bin"));
        assert_eq!(sh(&line, &dir, TIMEOUT).stdout.trim(), "/nvm/bin:/a folder/bin:/bin");
        assert_eq!(with_path("ls", OsStr::new("/it's/bin")), "ls", "never broken quotes");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_line_runs_in_the_folder_and_keeps_both_streams() {
        let dir = folder();
        std::fs::write(dir.join("here.txt"), "x").unwrap();
        let run = sh("ls; echo oops >&2; exit 3", &dir, Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(run.stdout, "here.txt\n");
        assert_eq!(run.stderr, "oops\n");
        assert_eq!(run.exit_code, Some(3));
        assert!(!run.timed_out && run.failed.is_none());
        assert_eq!(run.card_lines(), vec!["here.txt".to_owned(), "oops".to_owned()]);
    }

    #[test]
    fn a_line_past_the_timeout_is_stopped_with_what_it_started() {
        let dir = folder();
        let started = Instant::now();
        let run = sh("echo begun; sleep 30 & sleep 30", &dir, Duration::from_millis(300));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert!(run.timed_out);
        assert_eq!(run.exit_code, None);
        assert_eq!(run.stdout, "begun\n");
        assert!(run.card_lines().last().unwrap().starts_with("Stopped after"));
    }

    #[test]
    fn output_over_the_cap_keeps_its_head_and_tail() {
        let text = format!("HEAD{}TAIL", "é".repeat(40_000));
        let capped = cap(&text, OUTPUT_CAP);
        assert!(capped.len() <= OUTPUT_CAP + 64, "{}", capped.len());
        assert!(capped.starts_with("HEAD") && capped.ends_with("TAIL"));
        assert!(capped.contains("bytes cut"));
        assert_eq!(cap("short", OUTPUT_CAP), "short");
    }

    #[test]
    fn the_note_is_claude_codes_shape_within_the_cap() {
        let run = ShellRun { stdout: "a\n".repeat(50_000), stderr: "e\n".repeat(50_000), exit_code: Some(1), ..Default::default() };
        let text = note("git log --oneline -5", &run);
        assert!(text.contains("<bash-input>git log --oneline -5</bash-input>"));
        assert!(text.contains("<bash-stdout>a\n") && text.contains("</bash-stdout><bash-stderr>e\n"));
        assert!(text.ends_with("Exit code 1."));
        assert!(text.len() <= OUTPUT_CAP + 512, "{}", text.len());
        let ok = note("true", &ShellRun { exit_code: Some(0), ..Default::default() });
        assert!(ok.ends_with("<bash-stdout></bash-stdout><bash-stderr></bash-stderr>"), "{ok}");
    }
}
