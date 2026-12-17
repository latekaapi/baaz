//! Started through a link named like a shell, the bridge starts that shell
//! answering to macOS's privacy checks as itself, and ends as it ended.

use std::process::Command;

extern "C" {
    fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
}

fn link_named(test: &str, name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("baaz-disclaim-test-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let link = dir.join(name);
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_mcp-bridge"), &link).expect("link");
    (dir, link)
}

#[test]
fn a_shell_started_through_the_link_is_responsible_for_itself() {
    let (dir, link) = link_named("responsible", "zsh");
    let report = dir.join("report");
    // The shell reports its own pid and whether the variable reached it,
    // then waits so the test can ask about it while it runs.
    let script = format!("echo $$ ${{BAAZ_DISCLAIM_PROGRAM:-gone}} > {}; sleep 3", report.display());
    let mut trampoline = Command::new(&link).args(["-c", &script]).env("BAAZ_DISCLAIM_PROGRAM", "/bin/sh").spawn().expect("starts");
    let mut line = String::new();
    for _ in 0..100 {
        line = std::fs::read_to_string(&report).unwrap_or_default();
        if line.ends_with('\n') {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let mut parts = line.split_whitespace();
    let shell: libc::pid_t = parts.next().and_then(|pid| pid.parse().ok()).expect("the shell wrote its pid");
    // SAFETY: a plain query by pid.
    let responsible = unsafe { responsibility_get_pid_responsible_for_pid(shell) };
    let _ = trampoline.kill();
    let _ = trampoline.wait();
    let _ = std::fs::remove_dir_all(&dir);
    assert_ne!(shell as u32, trampoline.id(), "the shell is a child, not the trampoline itself");
    assert_eq!(responsible, shell, "the shell answers as its parent");
    assert_eq!(parts.next(), Some("gone"), "the trampoline's variable leaked into the shell");
}

#[test]
fn the_trampoline_ends_as_the_shell_ended() {
    let (dir, link) = link_named("ends", "bash");
    let status = Command::new(&link).args(["-c", "exit 7"]).env("BAAZ_DISCLAIM_PROGRAM", "/bin/sh").status().expect("runs");
    let killed = Command::new(&link).args(["-c", "kill -TERM $$"]).env("BAAZ_DISCLAIM_PROGRAM", "/bin/sh").status().expect("runs");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(status.code(), Some(7));
    use std::os::unix::process::ExitStatusExt as _;
    assert_eq!(killed.signal(), Some(libc::SIGTERM));
}

#[test]
fn a_hang_up_reaches_the_shell() {
    let (dir, link) = link_named("hangup", "zsh");
    let mut trampoline = Command::new(&link).args(["-c", "sleep 30"]).env("BAAZ_DISCLAIM_PROGRAM", "/bin/sh").spawn().expect("starts");
    std::thread::sleep(std::time::Duration::from_millis(300));
    // SAFETY: our own child.
    unsafe { libc::kill(trampoline.id() as libc::pid_t, libc::SIGHUP) };
    let status = trampoline.wait().expect("ends");
    let _ = std::fs::remove_dir_all(&dir);
    use std::os::unix::process::ExitStatusExt as _;
    assert_eq!(status.signal(), Some(libc::SIGHUP), "the trampoline outlived the hang-up or ended otherwise: {status:?}");
}

#[test]
fn called_by_its_own_name_it_is_the_bridge() {
    // A stray variable never turns the bridge into a trampoline.
    let out = Command::new(env!("CARGO_BIN_EXE_mcp-bridge")).arg("--help").env("BAAZ_DISCLAIM_PROGRAM", "/bin/sh").output().expect("runs");
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: mcp-bridge"));
}
