//! The replay window (spec §2.4): per pairing and direction, up to 64 sender
//! epochs with their highest counter. A counter at or below the highest for
//! its epoch is a replay; a new epoch is taken only if its timestamp is within
//! 24 h and newer than the oldest remembered. The window survives a restart.

use baaz_remote::replay::{ReplayWindow, Replayed, MAX_AGE_MS, MAX_EPOCHS};

const NOW: u64 = 1_765_800_000_000;

fn epoch(ms: u64, rand: u16) -> u64 {
    (ms << 16) | rand as u64
}

#[test]
fn replayed_frame_rejected() {
    let mut w = ReplayWindow::default();
    let e = epoch(NOW, 1);
    assert_eq!(w.accept(e, 1, NOW), Ok(()));
    assert_eq!(w.accept(e, 2, NOW), Ok(()));
    assert_eq!(w.accept(e, 2, NOW), Err(Replayed::Seen), "same frame again");
    assert_eq!(w.accept(e, 1, NOW), Err(Replayed::Seen), "an older frame");
    assert_eq!(w.accept(e, 5, NOW), Ok(()), "a skipped counter is fine (frames get lost)");
}

#[test]
fn old_epoch_rejected() {
    let mut w = ReplayWindow::default();
    assert_eq!(w.accept(epoch(NOW - MAX_AGE_MS - 1, 9), 1, NOW), Err(Replayed::TooOld), "older than 24 h");
    assert_eq!(w.accept(epoch(NOW + MAX_AGE_MS + 1, 9), 1, NOW), Err(Replayed::TooOld), "more than 24 h ahead");
    // Fill the window with epochs one minute apart, then one more: the
    // oldest falls out, and replaying under it is refused.
    for i in 0..=MAX_EPOCHS as u64 {
        assert_eq!(w.accept(epoch(NOW - 3_600_000 + i * 60_000, 0), 1, NOW), Ok(()));
    }
    assert_eq!(w.accept(epoch(NOW - 3_600_000, 0), 2, NOW), Err(Replayed::TooOld), "evicted epoch");
    assert_eq!(w.accept(epoch(NOW - 3_600_000 - 1, 0), 1, NOW), Err(Replayed::TooOld), "older than the oldest remembered");
}

#[test]
fn two_live_epochs_ok() {
    // The page and the service worker are two senders with two epochs; their
    // frames interleave.
    let mut w = ReplayWindow::default();
    let page = epoch(NOW - 5_000, 1);
    let sw = epoch(NOW, 2);
    assert_eq!(w.accept(page, 1, NOW), Ok(()));
    assert_eq!(w.accept(sw, 1, NOW), Ok(()));
    assert_eq!(w.accept(page, 2, NOW), Ok(()), "the older live epoch keeps going");
    assert_eq!(w.accept(sw, 2, NOW), Ok(()));
    assert_eq!(w.accept(page, 2, NOW), Err(Replayed::Seen));
}

#[test]
fn window_survives_a_restart() {
    let mut w = ReplayWindow::default();
    let e = epoch(NOW, 3);
    w.accept(e, 7, NOW).unwrap();
    let kept = serde_json::to_string(&w).unwrap();
    let mut restarted: ReplayWindow = serde_json::from_str(&kept).unwrap();
    assert_eq!(restarted.accept(e, 7, NOW), Err(Replayed::Seen), "a captured frame replayed after a restart");
    assert_eq!(restarted.accept(e, 8, NOW), Ok(()));
}

#[test]
fn check_does_not_record() {
    let w = ReplayWindow::default();
    let e = epoch(NOW, 4);
    assert_eq!(w.check(e, 1, NOW), Ok(()));
    assert_eq!(w.check(e, 1, NOW), Ok(()), "only accept records");
}
