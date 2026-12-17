//! Stream catch-up (spec §1.3): same epoch and a seq the ring still covers →
//! replay what came after; a gap past the ring, another epoch or nothing held
//! → snapshot. The phone side drops a stream on any gap.

use baaz_remote::stream::{CatchUp, Follow, Follower, Stream, RING_BYTES, RING_OPS};
use baaz_remote::wire::Have;

fn filled(n: u64) -> Stream<String> {
    let mut s = Stream::new(42);
    for i in 1..=n {
        assert_eq!(s.push(format!("op{i}")), i);
    }
    s
}

#[test]
fn replay_after_seq() {
    let s = filled(10);
    assert_eq!(s.catch_up(Some(Have { epoch: 42, seq: 7 })), CatchUp::Replay(vec![(8, "op8".into()), (9, "op9".into()), (10, "op10".into())]));
    assert_eq!(s.catch_up(Some(Have { epoch: 42, seq: 10 })), CatchUp::Replay(vec![]), "up to date: nothing to send");
}

#[test]
fn gap_forces_snapshot() {
    let s = filled(RING_OPS as u64 + 50);
    // The ring holds the last RING_OPS ops: 51..=306. Seq 50 is the one just
    // before its tail, still replayable; 49 is not.
    assert!(matches!(s.catch_up(Some(Have { epoch: 42, seq: 50 })), CatchUp::Replay(ops) if ops.len() == RING_OPS));
    assert_eq!(s.catch_up(Some(Have { epoch: 42, seq: 49 })), CatchUp::Snapshot);
    assert_eq!(s.catch_up(None), CatchUp::Snapshot, "nothing held");
    assert_eq!(s.catch_up(Some(Have { epoch: 42, seq: 999 })), CatchUp::Snapshot, "ahead of the Mac");
}

#[test]
fn ring_is_bounded_by_bytes_too() {
    let mut s = Stream::new(1);
    for _ in 0..10 {
        s.push("x".repeat(RING_BYTES / 4));
    }
    assert!(s.held_bytes() <= RING_BYTES);
    assert_eq!(s.catch_up(Some(Have { epoch: 1, seq: 2 })), CatchUp::Snapshot);
}

#[test]
fn restart_epoch_snapshots() {
    let s = filled(5);
    assert_eq!(s.catch_up(Some(Have { epoch: 41, seq: 5 })), CatchUp::Snapshot);
    let restarted: Stream<String> = Stream::new(43);
    assert_eq!(restarted.catch_up(Some(Have { epoch: 42, seq: 5 })), CatchUp::Snapshot);
}

#[test]
fn follower_drops_the_stream_on_a_gap_or_new_epoch() {
    let mut f = Follower::default();
    assert_eq!(f.accept(42, 3), Follow::Resubscribe, "nothing held: needs a snapshot first");
    f.reset(42, 3);
    assert_eq!(f.accept(42, 4), Follow::Apply);
    assert_eq!(f.accept(42, 4), Follow::Ignore, "a duplicate never corrupts");
    assert_eq!(f.accept(42, 6), Follow::Resubscribe, "seq 5 was missed");
    f.reset(42, 6);
    assert_eq!(f.accept(43, 7), Follow::Resubscribe, "new epoch");
    assert_eq!(f.have(), None, "a dropped stream holds nothing");
}

#[test]
fn epochs_fit_in_a_javascript_number() {
    use baaz_remote::stream::{fresh_epoch, EPOCH_MAX};
    for _ in 0..1000 {
        let e = fresh_epoch();
        assert!((1..=EPOCH_MAX).contains(&e));
    }
    assert_eq!(EPOCH_MAX, 9_007_199_254_740_991);
    let _ = Stream::<u32>::new(EPOCH_MAX);
    assert!(std::panic::catch_unwind(|| Stream::<u32>::new(EPOCH_MAX + 1)).is_err());
}
