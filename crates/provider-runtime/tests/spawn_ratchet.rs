//! Every child Baaz starts answers to macOS's privacy checks as itself
//! (`Responsibility::Disclaimed`), except the desktop driver. This test reads
//! the workspace's production code and holds every spawn site to the
//! disclaiming paths: `provider_runtime::run`, `ChildProcess::spawn` and
//! `session_spawn::spawn_in_new_session`. A `std::process::Command` is only
//! ever a builder.

use std::path::{Path, PathBuf};

/// Crates that are not part of the Baaz app's process tree.
const OTHER_PROCESSES: &[&str] = &[
    // `baaz-desktop` is the driver itself: it is meant to answer as Baaz,
    // and its own children (`plutil`, `ps`) are fixed commands.
    "desktop-driver",
    // Started by a provider CLI (already disclaimed), or by Baaz disclaimed
    // as a tab's `--tty-shell`; never as Baaz.
    "mcp-bridge",
    // A test harness binary for the phone relay, not shipped.
    "baaz-remote-sim",
];

/// Where a std `Command` may run, and the as-Baaz spawns may appear.
const RUNNERS: &[&str] = &["provider-runtime/src/run.rs", "provider-runtime/src/session_spawn.rs", "provider-runtime/src/process.rs"];

/// The only callers allowed to keep a child answering as Baaz: the desktop
/// driver's start and its `version`/`permissions` probes.
const AS_BAAZ: &[&str] = &["baaz/src/terminal/service/desktop_tools.rs"];

/// `.status()` and `.output()` calls on things that are not commands.
const NOT_COMMANDS: &[(&str, &str)] = &[
    ("provider-acp/src/fold.rs", "status()"),
    ("provider-codex/src/fold.rs", "status()"),
    ("baaz/src/overlay.rs", "rows.status()"),
    ("baaz/src/palette.rs", "self.status()"),
    ("baaz/src/remote/devices.rs", ".status()"),
    ("baaz/src/settings/devices.rs", ".status()"),
    ("baaz/src/remote/transport.rs", "r.status().as_u16()"),
];

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("crates dir").to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if matches!(name.as_ref(), "target" | "tests" | "benches" | "examples" | "fixtures") {
                continue;
            }
            rust_files(&path, out);
        } else if name.ends_with(".rs") && name != "tests.rs" && !name.ends_with("_tests.rs") {
            out.push(path);
        }
    }
}

/// The file's lines with `#[cfg(test)] mod … { … }` blocks and comments blanked.
fn production_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut i = 0;
    while i + 1 < lines.len() {
        let next = lines[i + 1].trim_start();
        let is_mod = next.starts_with("mod ") || next.starts_with("pub mod ") || next.starts_with("pub(crate) mod ");
        let cfg_test = lines[i].trim() == "#[cfg(test)]" || lines[i].trim().starts_with("#[cfg(all(test");
        if cfg_test && is_mod && !next.trim_end().ends_with(';') {
            let indent = lines[i + 1].len() - next.len();
            let mut j = i + 2;
            while j < lines.len() {
                let line = &lines[j];
                let line_indent = line.len() - line.trim_start().len();
                if line_indent == indent && line.trim_start().starts_with('}') {
                    break;
                }
                j += 1;
            }
            let end = (j + 1).min(lines.len());
            for line in lines.iter_mut().take(end).skip(i) {
                line.clear();
            }
            i = j;
        }
        i += 1;
    }
    for line in &mut lines {
        if line.trim_start().starts_with("//") {
            line.clear();
        }
    }
    lines
}

#[derive(Debug)]
struct Site {
    file: String,
    line: usize,
    text: String,
    why: &'static str,
}

fn violations() -> Vec<Site> {
    let root = crates_dir();
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    let mut found = Vec::new();
    for path in files {
        let rel = path.strip_prefix(&root).expect("under crates").to_string_lossy().into_owned();
        let krate = rel.split('/').next().unwrap_or_default();
        if OTHER_PROCESSES.contains(&krate) || RUNNERS.contains(&rel.as_str()) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        for (index, line) in production_lines(&text).iter().enumerate() {
            let mut flag = |why: &'static str| {
                found.push(Site { file: rel.clone(), line: index + 1, text: line.trim().to_owned(), why });
            };
            let not_command = NOT_COMMANDS.iter().any(|(file, needle)| rel == *file && line.contains(needle));
            for call in [".spawn()", ".output()", ".status()"] {
                if line.contains(call) && !not_command && !line.contains("run::") {
                    flag("a std Command run directly: use provider_runtime::run");
                }
            }
            if line.contains(".exec()") || line.contains("CommandExt") || line.contains("pre_exec") {
                flag("exec or pre_exec: the child would keep Baaz's privacy grants");
            }
            let as_baaz = ["spawn_as_baaz", "output_as_baaz", "spawn_in_new_session_as", "Responsibility::Baaz"];
            if as_baaz.iter().any(|name| line.contains(name)) && !AS_BAAZ.contains(&rel.as_str()) {
                flag("only the desktop driver may answer as Baaz");
            }
            if line.contains(".spawn_config(") && !rel.ends_with("terminal/disclaim.rs") {
                flag("a terminal shell spawned without Baaz's disclaiming spawner: use terminal::disclaim");
            }
        }
    }
    found
}

#[test]
fn every_child_baaz_starts_goes_through_a_disclaiming_path() {
    let found = violations();
    let report: Vec<String> = found.iter().map(|site| format!("{}:{}: {} — {}", site.file, site.line, site.why, site.text)).collect();
    assert!(report.is_empty(), "{} spawn sites keep Baaz's privacy grants:\n{}", report.len(), report.join("\n"));
}

/// The scan itself finds what it should, so an empty result means something.
#[test]
fn the_scan_sees_test_modules_as_tests_and_code_as_code() {
    let text = "fn a() { Command::new(\"x\").output(); }\n#[cfg(test)]\nmod tests {\n    fn b() { Command::new(\"y\").output(); }\n}\nfn c() {}\n";
    let lines = production_lines(text);
    assert!(lines[0].contains(".output()"));
    assert!(lines[3].is_empty(), "test code was scanned: {lines:?}");
    assert_eq!(lines[5], "fn c() {}");
}

/// Every as-Baaz spawn checks the seal first: in `session_spawn`, the one
/// place a child is spawned as Baaz is `spawn_suspended_and_check`, which
/// starts it suspended and resumes it only after checking the running
/// process against the seal. `spawn_sealed` is the one caller, and every
/// other path to `Responsibility::Baaz` (`spawn_as_baaz`, `output_as_baaz`)
/// goes through `spawn_in_new_session_as`, whose Baaz arm reads the launch
/// seal, checks the app (`desktop_ready`: the browser's helpers as signed,
/// an app the user cannot change) and calls it.
#[test]
fn every_as_baaz_spawn_checks_the_seal_first() {
    let path = crates_dir().join("provider-runtime/src/session_spawn.rs");
    let text = std::fs::read_to_string(&path).expect("session_spawn.rs");
    let lines = production_lines(&text);
    let mut bodies: Vec<(String, String)> = Vec::new();
    for line in &lines {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("fn ").or_else(|| trimmed.strip_prefix("pub fn ")) {
            bodies.push((rest.split('(').next().unwrap_or_default().to_owned(), String::new()));
        }
        if let Some((_, body)) = bodies.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    let body = |name: &str| bodies.iter().find(|(f, _)| f == name).map(|(_, b)| b.clone()).unwrap_or_default();
    let raw_baaz: Vec<&String> = bodies.iter().filter(|(_, b)| b.lines().any(|l| l.contains("spawn(") && l.contains("Responsibility::Baaz"))).map(|(f, _)| f).collect();
    assert_eq!(raw_baaz, vec!["spawn_suspended_and_check"], "the only as-Baaz spawn is spawn_suspended_and_check's");
    let checked = body("spawn_suspended_and_check");
    let (spawned, check, resume) = (checked.find("Responsibility::Baaz, true)"), checked.find(".check_running("), checked.find("SIGCONT"));
    assert!(spawned.is_some() && check.is_some() && resume.is_some(), "it spawns suspended, checks the process, resumes: {checked}");
    assert!(spawned < check && check < resume, "suspended, then checked, then resumed: {checked}");
    let callers: Vec<&String> = bodies.iter().filter(|(f, b)| f != "spawn_suspended_and_check" && b.contains("spawn_suspended_and_check(")).map(|(f, _)| f).collect();
    assert_eq!(callers, vec!["spawn_sealed"]);
    let arm = lines.iter().position(|line| line.contains("Responsibility::Baaz =>")).expect("the Baaz arm");
    let arm: String = lines[arm..(arm + 8).min(lines.len())].concat();
    let (seal, ready, spawned) = (arm.find("helper_seal::launch()"), arm.find("helper_seal::desktop_ready()"), arm.find("spawn_sealed("));
    assert!(seal.is_some() && ready.is_some() && spawned.is_some(), "the Baaz arm reads the launch seal, checks the app, spawns sealed: {arm}");
    assert!(ready < spawned, "the app is checked before the spawn: {arm}");
}
