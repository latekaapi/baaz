//! `baaz-desktop`: reads and drives other apps' windows for Baaz.
//!
//! `baaz-desktop permissions` prints whether this process may use
//! Accessibility and Screen Recording. It only asks macOS, never prompts.
//! Run from a shell, the answer belongs to whichever app launched the shell.

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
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
        _ => {
            eprintln!("usage: baaz-desktop permissions");
            std::process::exit(2);
        }
    }
}
