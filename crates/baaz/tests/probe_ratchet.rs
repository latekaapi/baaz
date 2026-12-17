//! Probe truth, part 2 (task 4.10, R7 / F20): the ratchet.
//!
//! The capture and scripting surface lives behind the `probe` cargo
//! feature, and what a capture changes about a run is one injected value,
//! `crate::runtime::Runtime`, not a check scattered through the code:
//!
//! * no `deterministic` call anywhere outside `runtime.rs` (in the core
//!   crate since; the core crates' sources are read too), and no
//!   `scripted_chrome` at all — a scripted run opens its lanes through
//!   the same open path as a real one, with a scripted factory in it;
//! * `steps`, `shot`, `bench`, `perf_budget`, `perf_turn` and the three
//!   per-feature step files are compiled only with `probe`, and every
//!   `fn step_*` outside them is too;
//! * gpui's `test-support` comes in only through `probe` (and the test
//!   build's dev-dependency), and the feature is on by default so every
//!   dev command keeps working;
//! * the release bundle turns the default features off, and the check
//!   build turns the probe back on.
//!
//! These pins read source text; they say nothing about behaviour, which the
//! unit tests and a `--no-default-features` build cover.

use std::path::{Path, PathBuf};

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    crate_root().join("..").join("..")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Every `.rs` file under `src/` and under the two core crates'
/// (`crates/baaz-core/src`, `crates/baaz-browser-core/src`),
/// as `(path relative to src, text)`; a core file's path starts with its
/// crate's name.
fn sources() -> Vec<(String, String)> {
    let mut all = sources_under(&crate_root().join("src"), "");
    all.extend(sources_under(&crate_root().join("../baaz-core/src"), "baaz-core/"));
    all.extend(sources_under(&crate_root().join("../baaz-browser-core/src"), "baaz-browser-core/"));
    all
}

/// Every `.rs` file under `src`, as `(prefix + path relative to src, text)`.
fn sources_under(src: &Path, prefix: &str) -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("src reads").flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(src, &mut files);
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let rel = path.strip_prefix(src).expect("under src").to_string_lossy().replace('\\', "/");
            (format!("{prefix}{rel}"), read(&path))
        })
        .collect()
}

/// The files compiled only with `probe`, as their module declarations gate
/// them.
const PROBE_MODULES: [(&str, &str); 8] = [
    ("main.rs", "mod bench;"),
    ("main.rs", "mod perf_budget;"),
    ("main.rs", "mod perf_turn;"),
    ("main.rs", "mod shot;"),
    ("main.rs", "mod steps;"),
    ("session.rs", "mod scripting;"),
    ("app/sessions/mod.rs", "mod steps;"),
    ("browser/mod.rs", "mod steps;"),
];

/// The files those declarations name, relative to `src/`.
const PROBE_FILES: [&str; 8] = [
    "bench.rs",
    "perf_budget.rs",
    "perf_turn.rs",
    "shot.rs",
    "steps.rs",
    "session/scripting.rs",
    "app/sessions/steps.rs",
    "browser/steps.rs",
];

/// Whether the item starting at line `at` carries `#[cfg(feature = "probe")]`
/// among the attributes and doc comments right above it.
fn gated(lines: &[&str], at: usize) -> bool {
    let mut i = at;
    while i > 0 {
        let above = lines[i - 1].trim();
        if above == "#[cfg(feature = \"probe\")]" {
            return true;
        }
        if above.starts_with("///") || above.starts_with("#[") || above.starts_with("//") {
            i -= 1;
            continue;
        }
        return false;
    }
    false
}

/// The lines of `text` before its unit-test module (tests always build with
/// the default features, so they may name the probe freely).
fn non_test_lines(text: &str) -> Vec<&str> {
    let lines: Vec<&str> = text.lines().collect();
    let end = lines
        .iter()
        .position(|line| {
            let line = line.trim();
            line.starts_with("mod tests") || (line.starts_with("mod ") && line.contains("tests {"))
        })
        .unwrap_or(lines.len());
    lines[..end].to_vec()
}

#[test]
fn no_deterministic_check_lives_outside_the_runtime() {
    let mut hits = Vec::new();
    for (rel, text) in sources() {
        if rel == "baaz-core/runtime.rs" {
            continue;
        }
        for (n, line) in text.lines().enumerate() {
            if line.contains("deterministic()") || line.contains("scripted_chrome()") {
                hits.push(format!("{rel}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    assert!(hits.is_empty(), "a capture is a property of the runtime, not a check:\n{}", hits.join("\n"));
    let runtime = read(&crate_root().join("../baaz-core/src/runtime.rs"));
    assert!(!runtime.contains("scripted_chrome()"), "no scripted-chrome check, even in the runtime");
}

fn screenshot_checks(rel: &str, text: &str) -> Vec<String> {
    if rel == "main.rs" {
        return Vec::new();
    }
    text.lines()
        .enumerate()
        .filter(|(_, line)| line.split_whitespace().collect::<String>().contains("args.screenshot"))
        .map(|(n, line)| format!("{rel}:{}: {}", n + 1, line.trim()))
        .collect()
}

#[test]
fn raw_screenshot_args_stay_at_the_runtime_entry_point() {
    let hits: Vec<_> = sources().iter().flat_map(|(rel, text)| screenshot_checks(rel, text)).collect();
    assert!(hits.is_empty(), "only main may read the screenshot arg:\n{}", hits.join("\n"));
}

#[test]
fn the_screenshot_ratchet_detects_a_planted_offender() {
    let offender = "let still = self.args . screenshot.is_some();";
    assert_eq!(screenshot_checks("app/window_sync.rs", offender),
        [format!("app/window_sync.rs:1: {offender}")]);
    assert!(screenshot_checks("main.rs", offender).is_empty());
    assert!(screenshot_checks("browser/pages.rs", "state.screenshot()").is_empty());
}

#[test]
fn the_probe_modules_compile_only_with_the_probe() {
    let src = crate_root().join("src");
    for (file, decl) in PROBE_MODULES {
        let text = read(&src.join(file));
        let lines: Vec<&str> = text.lines().collect();
        let at = lines
            .iter()
            .position(|line| line.trim() == decl)
            .unwrap_or_else(|| panic!("{file} declares `{decl}`"));
        assert!(gated(&lines, at), "{file}: `{decl}` is behind #[cfg(feature = \"probe\")]");
    }
    for file in PROBE_FILES {
        assert!(src.join(file).is_file(), "{file} exists (rename it here too)");
    }
}

#[test]
fn every_step_verb_handler_is_probe_only() {
    let mut open = Vec::new();
    for (rel, text) in sources() {
        if PROBE_FILES.contains(&rel.as_str()) || rel.contains("/tests/") {
            continue;
        }
        let lines = non_test_lines(&text);
        for (n, line) in lines.iter().enumerate() {
            if line.contains("fn step_") && !gated(&lines, n) {
                open.push(format!("{rel}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    assert!(
        open.is_empty(),
        "a `step_*` function is a probe verb: gate it, or name production code for what it does:\n{}",
        open.join("\n")
    );
}

#[test]
fn test_support_comes_only_through_the_probe() {
    let manifest = read(&crate_root().join("Cargo.toml"));
    let section = |name: &str| -> String {
        let start = manifest.find(&format!("[{name}]")).unwrap_or_else(|| panic!("[{name}] exists"));
        let rest = &manifest[start + name.len() + 2..];
        let end = rest.find("\n[").unwrap_or(rest.len());
        rest[..end].to_owned()
    };
    let features = section("features");
    assert!(features.contains("default = [\"probe\"]"), "the probe is on by default: every dev command keeps it");
    let probe = features.lines().find(|line| line.starts_with("probe = ")).expect("a probe feature");
    for wanted in ["gpui/test-support", "gpui_platform/test-support"] {
        assert!(probe.contains(wanted), "`probe` turns on {wanted}");
    }
    // The probe is the only way in: no other feature names test-support
    // (Feedback Mode's `window-capture` went with it, plan 4.11b), so the
    // shipped app carries none of it.
    for line in features.lines().filter(|line| !line.trim_start().starts_with('#')) {
        if line.contains("test-support") {
            assert!(line.starts_with("probe = "), "test-support outside the probe: `{line}`");
        }
    }
    assert!(!features.contains("window-capture"), "no `window-capture` feature exists");
    // The core crate's own probe (on by default for its tests) reaches the
    // app only through this crate's `probe`: the workspace pins it with no
    // default features.
    assert!(probe.contains("baaz-core/probe"), "`probe` turns on the core's probe");
    let workspace = read(&repo_root().join("Cargo.toml"));
    let core_entry = workspace
        .lines()
        .find(|line| line.starts_with("baaz-core = "))
        .expect("the workspace names baaz-core");
    assert!(core_entry.contains("default-features = false"), "baaz-core comes in without its default probe: `{core_entry}`");
    let dependencies = section("dependencies");
    assert!(
        !dependencies.contains("test-support"),
        "no dependency turns on test-support unconditionally: the release build must not carry it"
    );
}

#[test]
fn the_release_bundle_builds_without_the_probe() {
    let bundle = read(&repo_root().join("scripts/bundle.sh"));
    let builds: Vec<&str> = bundle
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("cargo build --release -p baaz"))
        .collect();
    assert!(!builds.is_empty(), "bundle.sh builds baaz");
    for build in builds {
        assert!(
            build.contains("--no-default-features"),
            "every release build of baaz in bundle.sh drops the default probe: `{build}`"
        );
        for named in ["test-support", "window-capture", "baaz/probe"] {
            assert!(!build.contains(named), "a release build names no test-support feature ({named}): `{build}`");
        }
    }
    assert!(
        bundle.contains("PROBE_FEATURE=\"baaz/probe\"") && bundle.contains("BAAZ_PROBE"),
        "only BAAZ_PROBE=1 puts the probe back"
    );
    let check = read(&repo_root().join("scripts/baaz-check.sh"));
    assert!(check.contains("BAAZ_PROBE=1"), "the check build is driven by --steps: it keeps the probe");
}

#[test]
fn a_build_without_the_probe_refuses_probe_runs_loudly() {
    let main = read(&crate_root().join("src/main.rs"));
    for flag in ["\"--steps\"", "\"--screenshot\"", "\"--replay\"", "\"--bench\"", "\"--perf-turn\"", "\"--no-connect\""] {
        let listed = main
            .split("const PROBE_FLAGS")
            .nth(1)
            .and_then(|rest| rest.split("];").next())
            .is_some_and(|list| list.contains(flag));
        assert!(listed, "{flag} is refused by name without the probe");
    }
    assert!(
        main.contains("is a probe flag, and this build has no probe"),
        "the refusal says why"
    );
    assert!(
        main.contains("BAAZ_DETERMINISTIC=1 is a probe run, and this build has no probe"),
        "a capture's environment is refused too, never run as a person's app"
    );
    assert!(
        main.contains("BAAZ_NO_ACTIVATE is a probe flag, and this build has no probe"),
        "the no-activate flag is refused without the probe, never silently honoured"
    );
}

/// The phone suite's no-activate flag lives in the runtime, behind the
/// probe: a bare environment read anywhere else, or a launch that
/// activates around it, would let a shipped build honour it or the suite
/// steal the person's focus.
#[test]
fn no_activate_is_the_runtimes_and_the_probes() {
    let core = read(&repo_root().join("crates/baaz-core/src/runtime.rs"));
    let at = core.find("pub fn no_activate()").expect("the runtime owns the flag");
    let body = core[at..].split_once("\n}\n").expect("the function").0;
    assert!(body.contains("cfg!(feature = \"probe\")"), "honoured only with the probe");
    let src = crate_root().join("src");
    let mut stack = vec![src];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("src").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let text = read(&path);
            let reads = text.matches("var(\"BAAZ_NO_ACTIVATE\")").count() + text.matches("var_os(\"BAAZ_NO_ACTIVATE\")").count();
            let refusal = usize::from(path.ends_with("main.rs"));
            assert!(reads <= refusal, "{} reads BAAZ_NO_ACTIVATE itself", path.display());
        }
    }
    let main = read(&crate_root().join("src/main.rs"));
    for (label, anchor) in [("launch", "runtime::activate_on_launch(cx);\n    });\n}"), ("reopen", "runtime::activate_on_launch(cx);\n        }\n    });")] {
        assert!(main.contains(anchor), "the {label} activation goes through the runtime");
    }
}

/// Scripted usage readings stamp their reset times from the capture clock's
/// "now", so a countdown reads the same however long after the fixture was
/// written the capture runs.
#[test]
fn the_usage_fixture_reads_the_capture_epoch() {
    let script = read(&repo_root().join("scripts/uiprobe.py"));
    let at = script.find("def _usage_script():").expect("the usage fixture");
    let body = script[at..].split_once("\n\n").expect("the fixture function").0;
    assert!(!body.contains("time.time()"), "the usage fixture reads the wall clock");

    // Execute just the fixture function. Importing uiprobe itself would
    // create the capture entries and their temporary state directories.
    let output = std::process::Command::new("python3")
        .args(["-c", &format!("{body}\nimport json\nprint(json.dumps(_usage_script()))")])
        .output()
        .expect("python3 can evaluate the usage fixture");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let statuses: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).expect("usage statuses");
    let epoch = baaz_core::clock::FROZEN_EPOCH_MS / 1_000;
    let expected = [
        ("muse", vec![2 * 86400]),
        ("claude-code", vec![41 * 60, (2 * 24 + 4) * 3600]),
        ("codex", vec![7 * 86400]),
    ];
    assert_eq!(statuses.len(), expected.len());
    for (status, (provider, offsets)) in statuses.iter().zip(expected) {
        assert_eq!(status["provider"], provider);
        let windows = status["usage"]["windows"].as_array().expect("usage windows");
        let resets: Vec<_> = windows.iter().map(|window| window["resets_at"].as_u64().expect("reset timestamp")).collect();
        assert_eq!(resets, offsets.into_iter().map(|offset| epoch + offset).collect::<Vec<_>>(), "{provider} reset timestamps");
        assert_eq!(status["checked_at"], epoch, "{provider} status timestamp");
        assert_eq!(status["usage"]["as_of"], epoch, "{provider} usage timestamp");
    }
}

/// The desktop tools reach the native driver only where the runtime says
/// so: a desktop driver is named only by the module that runs it and by the
/// one function that maps `runtime::desktop_backend()` onto it, and the
/// `desktop-fake` scenarios that seed captures sit behind the probe.
#[test]
fn the_desktop_backend_is_chosen_once_and_faked_only_under_the_probe() {
    for (rel, text) in sources() {
        let lines = non_test_lines(&text);
        // The mapping: from `fn desktop_driver` to the end of its body.
        let mapping = lines.iter().position(|line| line.starts_with("fn desktop_driver() -> DesktopDriver {")).map(|start| {
            let end = lines[start..].iter().position(|line| *line == "}").map_or(lines.len(), |n| start + n);
            (start, end)
        });
        if let Some((start, end)) = mapping {
            assert!(lines[start..end].iter().any(|line| line.contains("runtime::desktop_backend()")), "{rel}: desktop_driver asks the runtime");
        }
        for (n, line) in lines.iter().enumerate() {
            let in_mapping = mapping.is_some_and(|(start, end)| (start..end).contains(&n));
            if line.contains("DesktopDriver::") && !in_mapping && !rel.ends_with("desktop_tools.rs") {
                panic!("{rel}:{}: picks a desktop driver itself; ask runtime::desktop_backend()", n + 1);
            }
            // A probe-only file is gated whole, by its `mod` line.
            if line.contains("desktop-fake") && !gated(&lines, n) && !PROBE_FILES.contains(&rel.as_str()) {
                panic!("{rel}:{}: desktop-fake outside the probe", n + 1);
            }
        }
    }
}
