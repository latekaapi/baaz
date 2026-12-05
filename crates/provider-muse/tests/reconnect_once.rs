//! One reconnect at a time: a connection loss and a person's Reconnect
//! that arrive together respawn the child once, not twice (two children,
//! the first one's resumes talking to a dead client, the crash count
//! charged twice). The stand-in `muse` is the puppet
//! (`tests/fixtures/model_list_puppet.py`) behind a wrapper that notes each
//! start and takes a moment to come up, so the two calls overlap. No model
//! is reached; nothing here is a real `muse`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use provider::runtime::RespawnBackoff;
use provider::ConnectInfo;
use provider_muse::MuseHub;

/// The wrapper: writes `start.<pid>` into `dir`, waits a moment, then runs
/// the puppet.
fn wrapper(dir: &Path) -> PathBuf {
    let puppet = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/model_list_puppet.py");
    let program = dir.join("muse-wrapper");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\ntouch '{}/start.'$$\nsleep 0.3\nexec python3 '{}' \"$@\"\n",
            dir.display(),
            puppet.display()
        ),
    )
    .expect("wrapper");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    program
}

fn starts(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("start."))
        .count()
}

#[test]
fn two_reconnects_at_once_start_one_child() {
    let dir = std::env::temp_dir().join(format!("provider-muse-reconnect-once-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let program = wrapper(&dir);
    let hub = MuseHub::connect(program.to_str().expect("utf-8"), &ConnectInfo::new("baaz", "0.1.0"))
        .expect("the stand-in shakes hands — is python3 on PATH?");
    hub.set_respawn_backoff(RespawnBackoff::new(
        Duration::from_millis(50),
        Duration::from_millis(100),
        Duration::from_secs(60),
        3,
    ));
    assert_eq!(starts(&dir), 1, "the first child");

    let barrier = Arc::new(Barrier::new(2));
    let callers: Vec<_> = (0..2)
        .map(|_| {
            let (hub, barrier) = (hub.clone(), Arc::clone(&barrier));
            std::thread::spawn(move || {
                barrier.wait();
                hub.reconnect()
            })
        })
        .collect();
    for caller in callers {
        let refused = caller.join().expect("the caller returns").expect("the reconnect went through");
        assert!(refused.is_empty(), "nothing was followed, nothing refused: {refused:?}");
    }
    assert_eq!(starts(&dir), 2, "the two calls respawned the child once");
    assert!(hub.handshake().is_some(), "the new child answered");

    // The crash count was charged once: two more reconnects in the window
    // still go through before the third gives up.
    hub.reconnect().expect("the second crash respawns");
    assert!(hub.reconnect().is_err(), "the third crash in the window gives up");

    hub.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
