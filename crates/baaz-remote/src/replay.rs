//! The replay window (spec §2.4): one per pairing and direction.
//!
//! Every sender process (a Mac bridge, each phone page load, each service
//! worker wake) picks a fresh epoch — unix ms ‖ 16 random bits — and counts
//! its frames from 1. The receiver remembers up to [`MAX_EPOCHS`] epochs with
//! the highest counter seen in each. A frame is taken only when its counter
//! is above that; a new epoch only when its timestamp is within
//! [`MAX_AGE_MS`] of now and newer than the oldest epoch remembered.
//!
//! The window serialises, so the Mac keeps it in `remote.json` and writes
//! the high-water mark **before** it applies a command: a restart cannot be
//! replayed into.

use serde::{Deserialize, Serialize};

/// The most sender epochs remembered.
pub const MAX_EPOCHS: usize = 64;
/// How far a new epoch's timestamp may be from now, ms.
pub const MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;

/// Why a frame was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replayed {
    /// Its counter is not above the highest seen in its epoch.
    Seen,
    /// Its epoch is too old, too far ahead, or older than every one remembered.
    TooOld,
}

/// Remembered epochs and their highest counters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplayWindow {
    /// `(epoch, highest counter)`, oldest timestamp first.
    epochs: Vec<(u64, u64)>,
}

/// The ms timestamp inside an epoch.
pub fn epoch_ms(epoch: u64) -> u64 {
    epoch >> 16
}

impl ReplayWindow {
    /// Whether frame `ctr` of `epoch` would be taken at `now` (ms).
    pub fn check(&self, epoch: u64, ctr: u64, now: u64) -> Result<(), Replayed> {
        if let Some((_, max)) = self.epochs.iter().find(|(e, _)| *e == epoch) {
            return if ctr > *max { Ok(()) } else { Err(Replayed::Seen) };
        }
        let at = epoch_ms(epoch);
        if at.abs_diff(now) > MAX_AGE_MS {
            return Err(Replayed::TooOld);
        }
        // An unknown epoch older than the oldest remembered may be one that
        // was evicted: refused.
        if self.epochs.first().is_some_and(|(oldest, _)| epoch < *oldest) {
            return Err(Replayed::TooOld);
        }
        Ok(())
    }

    /// Take frame `ctr` of `epoch` at `now`: check it, then record it.
    pub fn accept(&mut self, epoch: u64, ctr: u64, now: u64) -> Result<(), Replayed> {
        self.check(epoch, ctr, now)?;
        match self.epochs.iter_mut().find(|(e, _)| *e == epoch) {
            Some((_, max)) => *max = ctr,
            None => {
                self.epochs.push((epoch, ctr));
                self.epochs.sort_by_key(|(e, _)| *e);
                while self.epochs.len() > MAX_EPOCHS {
                    self.epochs.remove(0);
                }
            }
        }
        Ok(())
    }
}
