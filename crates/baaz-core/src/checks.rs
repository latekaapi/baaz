//! The check Baaz runs: found, not typed. One runner,
//! shared by orchestration's verdict (14.5) and goals (Stage 15).
//!
//! [`detect`] reads the folder for its test command, in this order: the
//! project's own `.baaz/project.toml` `check` ([`declared`]; a worktree's
//! comes from its project folder when it has none of its own), a `package.json` `test`
//! script (with the package manager its lock file names), `Cargo.toml`,
//! Python (`pyproject.toml` / `pytest.ini` / `setup.cfg` with pytest, or a
//! `tests/` folder of `test_*.py`), `go.mod`, a `Makefile` `test:` target.
//! Nothing found means [`Check::Parse`]: a commit exists and the changed
//! files parse.
//!
//! [`run`] runs a command in a folder with a deadline, the project's `path`
//! folders in front of `PATH`, and keeps the tail of its output: what a failing check sends back. Checks of one project run
//! one at a time ([`one_at_a_time`]), and a failure that is the
//! environment's — a missing tool or dependency folder — is told apart
//! from the work's ([`environment_cause`], docs/90 5.10).

use std::path::Path;
use std::time::{Duration, Instant};

/// What a check is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    /// A shell command that must exit 0.
    Command(String),
    /// No command found: the changed files must parse.
    Parse,
}

impl Check {
    pub fn describe(&self) -> String {
        match self {
            Self::Command(command) => format!("`{command}` exits 0"),
            Self::Parse => "the changed files parse".into(),
        }
    }
}

/// The check the folder's `.baaz/project.toml` declares. Anyone who can
/// write there decides it, so Baaz shows it to the person before it runs
/// (docs/90 12.9).
/// In a worktree it is the worktree's own file, else the project folder's
/// (a file kept out of git is in no worktree), with `.baaz/local.toml` on
/// top ([`crate::project::read_for`]).
pub fn declared(folder: &Path) -> Option<String> {
    crate::project::read_for(folder).check
}

/// Find the folder's check (see the module doc).
pub fn detect(folder: &Path) -> Check {
    let read = |name: &str| std::fs::read_to_string(folder.join(name)).ok();
    if let Some(check) = declared(folder) {
        return Check::Command(check);
    }
    if let Some(package) = read("package.json") {
        let has_test = serde_json::from_str::<serde_json::Value>(&package)
            .ok()
            .and_then(|v| v.pointer("/scripts/test").and_then(|t| t.as_str()).map(str::to_owned))
            .is_some_and(|t| !t.contains("no test specified"));
        if has_test {
            let runner = if folder.join("pnpm-lock.yaml").exists() {
                "pnpm"
            } else if folder.join("yarn.lock").exists() {
                "yarn"
            } else if folder.join("bun.lockb").exists() || folder.join("bun.lock").exists() {
                "bun"
            } else {
                "npm"
            };
            return Check::Command(format!("{runner} test"));
        }
    }
    if folder.join("Cargo.toml").exists() {
        return Check::Command("cargo test".into());
    }
    let pytest_config = read("pytest.ini").is_some()
        || read("pyproject.toml").is_some_and(|t| t.contains("pytest"))
        || read("setup.cfg").is_some_and(|t| t.contains("[tool:pytest]"));
    let python_tests = std::fs::read_dir(folder.join("tests"))
        .map(|entries| entries.flatten().any(|e| e.file_name().to_string_lossy().starts_with("test_")))
        .unwrap_or(false)
        || std::fs::read_dir(folder).map(|entries| entries.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("test_") && name.ends_with(".py")
        })).unwrap_or(false);
    if pytest_config || python_tests {
        return Check::Command("pytest -q".into());
    }
    if folder.join("go.mod").exists() {
        return Check::Command("go test ./...".into());
    }
    if read("Makefile").is_some_and(|m| m.lines().any(|line| line.starts_with("test:"))) {
        return Check::Command("make test".into());
    }
    Check::Parse
}

/// The tool a check Baaz found by itself needs and this Mac does not have
/// ("pytest"); `None` when it is here, or when the project's file names the
/// command. Such a check says nothing about the work. Runs a shell.
pub fn missing_tool(check: &Check, folder: &Path) -> Option<String> {
    let Check::Command(command) = check else { return None };
    if declared(folder).is_some_and(|named| named == *command) {
        return None;
    }
    let tool = command.split_whitespace().next()?;
    let found = provider::runtime::run::status(provider::env_path::tool("/bin/sh").args(["-c", "command -v \"$0\" >/dev/null 2>&1", tool]).current_dir(folder));
    matches!(found, Ok(status) if !status.success()).then(|| tool.to_owned())
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub passed: bool,
    /// The exit code; `None` when killed at the deadline or never started.
    pub code: Option<i32>,
    /// The last lines of stdout and stderr together.
    pub tail: String,
    pub seconds: u64,
}

/// Lines of output an outcome keeps.
pub const TAIL_LINES: usize = 60;

/// Run `command` through the shell in `folder` until it ends or `deadline`
/// passes (then it is killed, and fails), with `env` on top of the login
/// `PATH`: a worktree's [`crate::worktrees::env_for_folder`], so the check
/// sees the `BAAZ_PORT` and paths its worker's own session sees. Blocks; off
/// the UI thread. Never run under test against a real project: tests point
/// it at temp folders.
pub fn run(folder: &Path, command: &str, deadline: Duration, env: &[(String, String)]) -> Outcome {
    let started = Instant::now();
    let mut shell = provider::env_path::tool("/bin/sh");
    shell.arg("-c").arg(format!("{command} 2>&1")).current_dir(folder);
    shell.envs(env.iter().map(|(key, value)| (key, value)));
    // Plan 100 §2.6: the project's `path` folders go in front.
    let login = shell.get_envs().find(|(key, _)| *key == "PATH").and_then(|(_, value)| value).map(|value| value.to_string_lossy().into_owned());
    let login = login.unwrap_or_else(|| std::env::var("PATH").unwrap_or_default());
    if let Some(path) = crate::project::path_with(&crate::project::read_for(folder).path, &login) {
        shell.env("PATH", path);
    }
    use provider::runtime::run::{self, Io, Stream};
    let child = run::spawn(&shell, Io::new(Stream::Null, Stream::Piped, Stream::Null));
    let mut child = match child {
        Ok(child) => child,
        Err(error) => return Outcome { passed: false, code: None, tail: format!("could not start `{command}`: {error}"), seconds: 0 },
    };
    let mut stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(out) = stdout.as_mut() {
            use std::io::Read as _;
            let _ = out.read_to_string(&mut text);
        }
        text
    });
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if started.elapsed() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    let text = reader.join().unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let mut tail = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    if code.is_none() {
        tail.push_str(&format!("\n{STOPPED} {} s)", deadline.as_secs()));
    }
    Outcome { passed: code == Some(0), code, tail, seconds: started.elapsed().as_secs() }
}

/// How [`run`]'s tail ends when the run was killed at its deadline.
const STOPPED: &str = "(stopped after";

/// docs/90 5.10: why a failed run is the environment's, not the
/// work's — the command or a tool it calls is not there (the shell's exit
/// 127 or its "command not found"), it never started, a dependency
/// folder is missing (Node's "Cannot find module", Python's "No module
/// named"), or it was killed at its deadline (a suite longer than Baaz
/// allows says nothing about the change). `None` when the failure is the
/// work's own (a test failed). What Baaz owns: it is never handed to a
/// worker to fix.
pub fn environment_cause(outcome: &Outcome) -> Option<String> {
    if outcome.passed {
        return None;
    }
    if outcome.code.is_none() {
        if let Some(line) = outcome.tail.lines().last().filter(|line| line.starts_with(STOPPED)) {
            let seconds = line.trim_start_matches(STOPPED).trim_end_matches(')').trim();
            return Some(format!("it was still running when Baaz stopped it after {seconds}"));
        }
    }
    const SIGNS: [&str; 6] = ["command not found", "not found in PATH", "Cannot find module", "ERR_MODULE_NOT_FOUND", "No module named", "could not start `"];
    let line = outcome.tail.lines().rev().find(|line| SIGNS.iter().any(|sign| line.contains(sign)));
    match (outcome.code, line) {
        (_, Some(line)) => Some(line.trim().to_owned()),
        (Some(127), None) => Some("a command it runs is not installed where it ran (exit 127)".to_owned()),
        _ => None,
    }
}

/// The key checks of one project share ([`one_at_a_time`]): the
/// repository's common git folder, so the project folder and every
/// worktree of it agree; the folder itself outside git.
pub fn project_key(folder: &Path) -> std::path::PathBuf {
    crate::git_ops::run_git(folder, &["rev-parse", "--path-format=absolute", "--git-common-dir"], crate::git_ops::READ_TIMEOUT)
        .ok()
        .map(|out| std::path::PathBuf::from(out.trim()))
        .and_then(|dir| dir.canonicalize().ok())
        .unwrap_or_else(|| folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf()))
}

/// docs/90 5.10: run `work` — a check in `folder` — while no other
/// check of the same project ([`project_key`]) runs in this process: two
/// workers' checks (or a land's) queue instead of sharing the machine (a
/// Lighthouse total-blocking-time reading failed with two runs side by
/// side). Checks of different projects still run at once. Blocks.
pub fn one_at_a_time<T>(folder: &Path, work: impl FnOnce() -> T) -> T {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};
    static LOCKS: OnceLock<Mutex<HashMap<std::path::PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let key = project_key(folder);
    let lock = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(PoisonError::into_inner).entry(key).or_default().clone();
    let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
    work()
}

/// Whether each changed file parses, by its kind (JSON, TOML, YAML-free:
/// the formats a parse can be checked for without a toolchain); other kinds
/// pass. `Err` names the first file that does not.
pub fn parse_files(folder: &Path, files: &[String]) -> Result<(), String> {
    for file in files {
        let path = folder.join(file);
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let ok = match path.extension().and_then(|e| e.to_str()) {
            Some("json") => serde_json::from_str::<serde_json::Value>(&text).map(drop).map_err(|e| e.to_string()),
            Some("toml") => toml_check(&text),
            _ => Ok(()),
        };
        ok.map_err(|why| format!("{file} does not parse: {why}"))?;
    }
    Ok(())
}

/// A light TOML check: every non-blank line is a table header, a key =
/// value, a comment, or inside a multi-line string/array.
fn toml_check(text: &str) -> Result<(), String> {
    let mut depth = 0i32;
    for (i, line) in text.lines().enumerate() {
        let t = line.trim();
        if depth > 0 || t.is_empty() || t.starts_with('#') || t.starts_with('[') || t.contains('=') {
            depth += t.matches('[').count() as i32 - t.matches(']').count() as i32;
            depth = depth.max(0);
            continue;
        }
        return Err(format!("line {} is not TOML", i + 1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("baaz-checks-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        for (name, text) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// detection on fixture repos.
    #[test]
    fn a_found_check_whose_tool_is_not_here_is_told_apart() {
        let dir = fixture(&[("a.txt", "a")]);
        let command = |line: &str| Check::Command(line.to_owned());
        assert_eq!(missing_tool(&command("baaz-no-such-tool -q"), &dir).as_deref(), Some("baaz-no-such-tool"));
        assert_eq!(missing_tool(&command("git status"), &dir), None);
        assert_eq!(missing_tool(&Check::Parse, &dir), None);
        let dir = fixture(&[(".baaz/project.toml", "check = \"baaz-no-such-tool -q\"\n")]);
        assert_eq!(missing_tool(&command("baaz-no-such-tool -q"), &dir), None, "the project's own word stands");
    }

    #[test]
    fn the_check_is_found_in_each_kind_of_project() {
        let cases: Vec<(Vec<(&str, &str)>, Check)> = vec![
            (vec![("package.json", r#"{"scripts":{"test":"vitest run"}}"#)], Check::Command("npm test".into())),
            (vec![("package.json", r#"{"scripts":{"test":"jest"}}"#), ("pnpm-lock.yaml", "")], Check::Command("pnpm test".into())),
            (vec![("package.json", r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#)], Check::Parse),
            (vec![("Cargo.toml", "[package]\nname = \"x\"\n")], Check::Command("cargo test".into())),
            (vec![("pyproject.toml", "[tool.pytest.ini_options]\n")], Check::Command("pytest -q".into())),
            (vec![("tests/test_shop.py", "def test_x(): pass\n")], Check::Command("pytest -q".into())),
            (vec![("go.mod", "module x\n")], Check::Command("go test ./...".into())),
            (vec![("Makefile", "build:\n\ttrue\ntest:\n\ttrue\n")], Check::Command("make test".into())),
            (vec![(".baaz/project.toml", "run = \"npm run dev\"\ncheck = \"just ci\"\n"), ("Cargo.toml", "")], Check::Command("just ci".into())),
            (vec![("README.md", "# nothing to run\n")], Check::Parse),
        ];
        for (files, want) in cases {
            let dir = fixture(&files);
            assert_eq!(detect(&dir), want, "{files:?}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn the_runner_keeps_the_tail_and_the_verdict() {
        let dir = fixture(&[]);
        let ok = run(&dir, "echo one; echo two", Duration::from_secs(10), &[]);
        assert!(ok.passed && ok.tail.ends_with("two"), "{ok:?}");
        let failed = run(&dir, "for i in $(seq 1 100); do echo line $i; done; exit 3", Duration::from_secs(10), &[]);
        assert_eq!((failed.passed, failed.code), (false, Some(3)));
        assert_eq!(failed.tail.lines().count(), TAIL_LINES);
        assert!(failed.tail.ends_with("line 100"));
        let slow = run(&dir, "sleep 5", Duration::from_millis(300), &[]);
        assert!(!slow.passed && slow.code.is_none() && slow.tail.contains("stopped after"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 5.10: a missing tool or dependency folder is the
    /// environment's; a failing test is the work's.
    #[test]
    fn a_missing_tool_is_the_environments_and_a_failing_test_is_not() {
        let dir = fixture(&[]);
        let missing = run(&dir, "no-such-tool-baaz-test --run", Duration::from_secs(10), &[]);
        assert_eq!(missing.code, Some(127));
        assert!(environment_cause(&missing).is_some_and(|why| why.contains("not found")), "{missing:?}");
        let module = Outcome { passed: false, code: Some(1), tail: "Error: Cannot find module 'vitest'\n    at x".into(), seconds: 0 };
        assert_eq!(environment_cause(&module).as_deref(), Some("Error: Cannot find module 'vitest'"));
        let failed = run(&dir, "echo 'FAIL src/a.test.ts > adds'; exit 1", Duration::from_secs(10), &[]);
        assert_eq!(environment_cause(&failed), None, "a failing test is the work's");
        let passed = run(&dir, "true", Duration::from_secs(10), &[]);
        assert_eq!(environment_cause(&passed), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A check sees the variables it is given (a worktree's `BAAZ_PORT`),
    /// as its worker's own session does.
    #[test]
    fn a_check_sees_the_environment_it_is_given() {
        let dir = fixture(&[]);
        let env = [("BAAZ_PORT".to_owned(), "4321".to_owned())];
        assert!(run(&dir, "test \"$BAAZ_PORT\" = 4321", Duration::from_secs(10), &env).passed);
        assert!(!run(&dir, "test \"$BAAZ_PORT\" = 4321", Duration::from_secs(10), &[]).passed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A run killed at its deadline is the environment's: a suite longer
    /// than Baaz allows says nothing about the change, so no worker is sent
    /// back to fix it. A test that fails and says "stopped" is still the
    /// work's.
    #[test]
    fn a_check_runs_with_the_projects_path_folders_in_front() {
        let dir = fixture(&[("bin/.keep", "")]);
        let bin = dir.join("bin");
        std::fs::create_dir_all(dir.join(".baaz")).unwrap();
        std::fs::write(dir.join(".baaz/local.toml"), format!("path = [\"{}\"]\n", bin.display())).unwrap();
        let outcome = run(&dir, "echo \"$PATH\"", Duration::from_secs(10), &[]);
        assert!(outcome.passed, "{outcome:?}");
        assert!(outcome.tail.trim().starts_with(&format!("{}:", bin.display())), "{}", outcome.tail);
        assert!(outcome.tail.contains("/usr/bin"), "the login PATH follows: {}", outcome.tail);
    }

    #[test]
    fn a_check_killed_at_its_deadline_is_the_environments() {
        let dir = fixture(&[]);
        let slow = run(&dir, "echo started; sleep 5", Duration::from_millis(300), &[]);
        assert_eq!(environment_cause(&slow).as_deref(), Some("it was still running when Baaz stopped it after 0 s"), "{slow:?}");
        let failed = Outcome { passed: false, code: Some(1), tail: "(stopped after 3 retries)".into(), seconds: 0 };
        assert_eq!(environment_cause(&failed), None, "an exit code is the work's own answer");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 5.10: two checks of one project queue (the second
    /// starts after the first ends, also from a worktree of it); another
    /// project's check does not wait.
    #[test]
    fn two_checks_of_one_project_queue() {
        let dir = fixture(&[("a.txt", "a\n")]);
        let git = |args: &[&str]| assert!(std::process::Command::new("git").current_dir(&dir).args(args).output().unwrap().status.success(), "{args:?}");
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "-A"]);
        git(&["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", "first"]);
        let wt = dir.with_extension("wt");
        git(&["worktree", "add", "-q", &wt.to_string_lossy()]);
        let log = dir.join("log");
        let step = format!("echo start >> {0}; sleep 0.4; echo end >> {0}", log.display());
        let runs: Vec<_> = [dir.clone(), wt.clone()]
            .into_iter()
            .map(|folder| {
                let step = step.clone();
                std::thread::spawn(move || one_at_a_time(&folder, || run(&folder, &step, Duration::from_secs(10), &[])))
            })
            .collect();
        for run in runs {
            assert!(run.join().unwrap().passed);
        }
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "start\nend\nstart\nend\n", "the second check waited for the first");
        // Another project is another key: it does not wait.
        let other = fixture(&[]);
        assert_ne!(project_key(&other), project_key(&dir));
        assert_eq!(project_key(&wt), project_key(&dir), "a worktree is its project's");
        let _ = std::fs::remove_dir_all(&wt);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn changed_files_must_parse_when_no_command_was_found() {
        let dir = fixture(&[("good.json", "{\"a\":1}"), ("bad.json", "{\"a\":"), ("c.toml", "[x]\na = 1\n"), ("notes.md", "anything")]);
        assert!(parse_files(&dir, &["good.json".into(), "c.toml".into(), "notes.md".into()]).is_ok());
        assert!(parse_files(&dir, &["bad.json".into()]).unwrap_err().starts_with("bad.json does not parse"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
