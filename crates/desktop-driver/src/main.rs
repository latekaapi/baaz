//! `baaz-desktop`: reads and drives other apps' windows for Baaz.
//!
//! ```text
//! baaz-desktop serve [--scripted] [--runs <dir>] [--timings]
//! baaz-desktop permissions
//! ```
//!
//! `serve` answers the line protocol of `desktop_core::wire` on stdin and
//! stdout until stdin closes. Baaz spawns it as a direct child, so macOS
//! asks Baaz, not this binary, for Accessibility and Screen Recording.
//! `--scripted` serves an in-memory fixture app instead of the real Mac
//! (tests and captures; needs no permission). Screenshots are kept under
//! `--runs` (default: a folder in the temp dir). `--timings` writes how
//! long each call took to stderr.
//!
//! `permissions` prints whether this process may use Accessibility and
//! Screen Recording. It only asks macOS, never prompts. Run from a shell,
//! the answer belongs to whichever app launched the shell.

mod backend;
mod native;
mod scripted;
mod server;

use std::io::{stdin, stdout, BufReader};
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("permissions") => {
            let status = cua_driver_sdk::current_mac_os_permission_status();
            println!(
                "{}",
                serde_json::json!({
                    "accessibility": status.accessibility,
                    "screen_recording": status.screen_recording,
                })
            );
        }
        Some("serve") => {
            let scripted = args.iter().any(|a| a == "--scripted");
            let runs = args
                .iter()
                .position(|a| a == "--runs")
                .and_then(|i| args.get(i + 1))
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("baaz-desktop-runs"));
            let timings = args.iter().any(|a| a == "--timings");
            let own = vec![std::process::id() as i32, parent_pid()];
            let input = BufReader::new(stdin().lock());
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
        _ => {
            eprintln!("usage: baaz-desktop serve [--scripted] [--runs <dir>] [--timings] | baaz-desktop permissions");
            std::process::exit(2);
        }
    }
}

/// The pid of the process that spawned this one (Baaz).
fn parent_pid() -> i32 {
    std::os::unix::process::parent_id() as i32
}
