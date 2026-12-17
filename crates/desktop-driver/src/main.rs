//! `baaz-desktop`: reads and drives other apps' windows for Baaz.
//!
//! ```text
//! baaz-desktop serve [--scripted] [--runs <dir>] [--timings]
//! baaz-desktop permissions
//! baaz-desktop test-capture
//! baaz-desktop replay [--scripted] [--runs <dir>] <run.jsonl>
//! ```
//!
//! `serve` answers the line protocol of `desktop_core::wire` on stdin and
//! stdout until stdin closes. Baaz spawns it as a direct child, so macOS
//! asks Baaz, not this binary, for Accessibility and Screen Recording; it
//! serves only that Baaz (`launched.rs`), and every request must say what
//! the person allowed.
//! `--scripted` serves an in-memory fixture app instead of the real Mac
//! (tests and captures; needs no permission). Screenshots are kept under
//! `--runs` (default: a folder in the temp dir). `--timings` writes how
//! long each call took to stderr.
//!
//! `permissions` prints whether this process may use Accessibility and
//! Screen Recording, and whether macOS 15+'s one-time capture alert has
//! been answered for the app it runs in. It only asks macOS, never
//! prompts. Run from a shell, the answer belongs to whichever app launched
//! the shell.
//!
//! `test-capture` captures a window of the process that started it (Baaz)
//! and lets macOS show that alert now, while the person is looking at
//! Settings › Desktop; the caller sets the environment that allows it.
//!
//! `replay` acts a logged run (`run-NNN.jsonl`, written beside each act's
//! images) again, each step's element re-found by its AX path, and prints
//! `{done, of}` and, if it ended early, why. Run by hand it allows what the
//! bare driver allows; Baaz's cards are not in the loop.

mod guard;
mod launched;
mod native;

use desktop_core::{scripted, server};
use std::io::{stdin, stdout, BufReader};
use std::path::PathBuf;

fn main() {
    // What it writes (screenshots, run logs) is only this user's to read.
    // SAFETY: sets this process's file-mode mask; nothing else runs yet.
    unsafe { libc::umask(0o077) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("permissions") => {
            let status = cua_driver_sdk::current_mac_os_permission_status();
            println!(
                "{}",
                serde_json::json!({
                    "accessibility": status.accessibility,
                    "screen_recording": status.screen_recording,
                    "capture_consented": platform_macos::capture_consent::direct_capture_consented(),
                })
            );
        }
        Some("test-capture") => {
            if let Err(e) = test_capture(parent_pid()) {
                eprintln!("baaz-desktop: {e}");
                std::process::exit(1);
            }
            println!("{}", serde_json::json!({"captured": true}));
        }
        Some("serve") => {
            let scripted = args.iter().any(|a| a == "--scripted");
            let runs = runs_dir(&args);
            let timings = args.iter().any(|a| a == "--timings");
            let mut own = vec![std::process::id() as i32, parent_pid()];
            // The real Mac is served to the Baaz that started it, only.
            // (`--scripted` drives an in-memory app and reaches nothing.)
            if !scripted {
                match launched::check(&launched::facts()) {
                    Ok(baaz) => own.extend(baaz),
                    Err(e) => {
                        eprintln!("baaz-desktop: {e}");
                        std::process::exit(3);
                    }
                }
            }
            let input = BufReader::new(stdin());
            let result = if scripted {
                server::Server::new(scripted::Scripted::default(), runs, own).with_timings(timings).serve(input, stdout().lock())
            } else {
                match native::Native::start(timings) {
                    Ok(backend) => server::Server::new(backend, runs, own).with_timings(timings).serve(input, stdout().lock()),
                    Err(e) => {
                        eprintln!("baaz-desktop: {e}");
                        std::process::exit(1);
                    }
                }
            };
            if let Err(e) = result {
                eprintln!("baaz-desktop: {e}");
                std::process::exit(1);
            }
        }
        Some("replay") => {
            let scripted = args.iter().any(|a| a == "--scripted");
            let runs = runs_dir(&args);
            let Some(log) = args.iter().skip(1).rfind(|a| a.ends_with(".jsonl")) else {
                eprintln!("baaz-desktop: replay needs a run-NNN.jsonl");
                std::process::exit(2);
            };
            let own = vec![std::process::id() as i32, parent_pid()];
            let result = read_run(log).and_then(|run| {
                if scripted {
                    server::Server::new(scripted::Scripted::default(), runs, own).replay("replay", &run, None)
                } else {
                    server::Server::new(native::Native::start(false)?, runs, own).replay("replay", &run, None)
                }
            });
            match result {
                Ok(out) => println!("{out}"),
                Err(e) => {
                    eprintln!("baaz-desktop: {e}");
                    std::process::exit(1);
                }
            }
        }
        _ => {
            eprintln!("usage: baaz-desktop serve [--scripted] [--runs <dir>] [--timings] | baaz-desktop permissions | baaz-desktop test-capture | baaz-desktop replay [--scripted] [--runs <dir>] <run.jsonl>");
            std::process::exit(2);
        }
    }
}

/// `--runs <dir>`, else a folder in the temp dir.
fn runs_dir(args: &[String]) -> PathBuf {
    args.iter()
        .position(|a| a == "--runs")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("baaz-desktop-runs"))
}

/// The steps of a run log, one JSON line each.
fn read_run(path: &str) -> Result<Vec<desktop_core::steplog::LoggedStep>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).map_err(|e| format!("{path}: {e}"))).collect()
}

/// One screenshot of `pid`'s first window that is on screen.
fn test_capture(pid: i32) -> Result<(), String> {
    use desktop_core::backend::Backend;
    let mut backend = native::Native::start(false)?;
    let windows = backend.windows(pid)?;
    let window = windows.iter().find(|w| w.on_screen && !w.minimized).or(windows.first()).ok_or("Baaz has no window to capture")?;
    backend.screenshot("setup", pid, window.window).map(drop)
}

/// The pid of the process that spawned this one (Baaz).
fn parent_pid() -> i32 {
    std::os::unix::process::parent_id() as i32
}
