//! Streams, replay and gaps (spec §1.3).
//!
//! The Mac keeps one list stream and one stream per subscribed session. Each
//! has an epoch (random per bridge start) and a seq that counts its changes,
//! and a ring of its last [`RING_OPS`] changes or [`RING_BYTES`] bytes. A
//! subscriber that holds the same epoch and a seq the ring still covers gets
//! the changes after it; anything else gets a snapshot. There is no partial
//! tail: a gap is a snapshot.

use std::collections::VecDeque;

use crate::wire::Have;

/// The most changes a ring holds.
pub const RING_OPS: usize = 256;
/// The most bytes (serialised) a ring holds.
pub const RING_BYTES: usize = 2 * 1024 * 1024;

/// How a subscriber catches up.
#[derive(Clone, Debug, PartialEq)]
pub enum CatchUp<T> {
    /// Send these changes, with their seqs, in order (possibly none).
    Replay(Vec<(u64, T)>),
    /// Send a whole snapshot at the stream's head.
    Snapshot,
}

/// The largest stream epoch: the phone reads epochs as JavaScript numbers,
/// which hold integers exactly only up to 2^53 − 1.
pub const EPOCH_MAX: u64 = (1 << 53) - 1;

/// A fresh random stream epoch within [`EPOCH_MAX`], never 0.
pub fn fresh_epoch() -> u64 {
    let mut bytes = [0u8; 8];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).expect("system randomness");
    (u64::from_le_bytes(bytes) & EPOCH_MAX).max(1)
}

/// One stream's epoch, seq and ring of recent changes.
pub struct Stream<T> {
    epoch: u64,
    seq: u64,
    ring: VecDeque<(u64, T, usize)>,
    bytes: usize,
}

impl<T: Clone + serde::Serialize> Stream<T> {
    /// A new stream under `epoch`, at seq 0. Panics when `epoch` is past
    /// [`EPOCH_MAX`]: the phone could not echo it back exactly.
    pub fn new(epoch: u64) -> Self {
        assert!(epoch <= EPOCH_MAX, "a stream epoch must fit in 53 bits");
        Self { epoch, seq: 0, ring: VecDeque::new(), bytes: 0 }
    }

    /// Record one change and return its seq. The ring drops its oldest
    /// changes to stay within [`RING_OPS`] and [`RING_BYTES`].
    pub fn push(&mut self, change: T) -> u64 {
        self.seq += 1;
        let size = serde_json::to_vec(&change).map_or(RING_BYTES, |bytes| bytes.len());
        self.ring.push_back((self.seq, change, size));
        self.bytes += size;
        while self.ring.len() > RING_OPS || self.bytes > RING_BYTES {
            let Some((_, _, dropped)) = self.ring.pop_front() else { break };
            self.bytes -= dropped;
        }
        self.seq
    }

    /// What a subscriber holding `have` needs: the changes after its seq when
    /// it holds this epoch and a seq no older than the ring's tail − 1,
    /// otherwise a snapshot.
    pub fn catch_up(&self, have: Option<Have>) -> CatchUp<T> {
        let Some(have) = have else { return CatchUp::Snapshot };
        let tail = self.ring.front().map_or(self.seq + 1, |(seq, _, _)| *seq);
        if have.epoch != self.epoch || have.seq > self.seq || have.seq + 1 < tail {
            return CatchUp::Snapshot;
        }
        CatchUp::Replay(
            self.ring.iter().filter(|(seq, _, _)| *seq > have.seq).map(|(seq, change, _)| (*seq, change.clone())).collect(),
        )
    }
}

impl<T> Stream<T> {
    /// The stream's epoch.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The last seq given out (0 before any change).
    pub fn head(&self) -> u64 {
        self.seq
    }

    /// Where the stream stands, as a subscriber would hold it.
    pub fn have(&self) -> Have {
        Have { epoch: self.epoch, seq: self.seq }
    }

    /// Serialised bytes the ring holds.
    pub fn held_bytes(&self) -> usize {
        self.bytes
    }
}

/// What a follower does with an incoming change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    /// The next change: apply it.
    Apply,
    /// Already applied (changes are idempotent upserts): drop it.
    Ignore,
    /// A gap or a new epoch: the follower dropped its state; re-subscribe for
    /// a snapshot.
    Resubscribe,
}

/// The phone's side of one stream: where it stands, and whether an incoming
/// change follows on.
#[derive(Clone, Debug, Default)]
pub struct Follower {
    at: Option<Have>,
}

impl Follower {
    /// Judge a change at (`epoch`, `seq`); on [`Follow::Apply`] the follower
    /// moves to it, on [`Follow::Resubscribe`] it holds nothing.
    pub fn accept(&mut self, epoch: u64, seq: u64) -> Follow {
        match self.at {
            Some(at) if at.epoch == epoch && seq == at.seq + 1 => {
                self.at = Some(Have { epoch, seq });
                Follow::Apply
            }
            Some(at) if at.epoch == epoch && seq <= at.seq => Follow::Ignore,
            _ => {
                self.at = None;
                Follow::Resubscribe
            }
        }
    }

    /// A snapshot (or a replay's base) landed at (`epoch`, `seq`).
    pub fn reset(&mut self, epoch: u64, seq: u64) {
        self.at = Some(Have { epoch, seq });
    }

    /// What to send in `have`.
    pub fn have(&self) -> Option<Have> {
        self.at
    }
}
