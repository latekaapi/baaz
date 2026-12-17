//! Change detection by turn hash (spec §1.2).
//!
//! The view's `take_dirty` has a single consumer, the view: the bridge must
//! never call it. Instead it keeps, per subscribed session, the hash of each
//! turn's projected JSON. On a runtime event the bridge marks the session
//! dirty; its coalescing tick calls [`TurnTracker::tick`], which re-projects
//! the last [`QUICK_TAIL`] turns, every turn it has not seen, and every turn
//! that held a pending card at the last look, and emits an upsert for each
//! changed hash. A full pass (`full`: on removed entries, or at most every
//! 5 s) re-projects everything and also tells removed turns.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Duration;

use aui_protocol::{Session, Turn};

use crate::asks::ask_of;
use crate::project::project_turn;
use crate::wire::{SessOp, WireTurn};

/// How many of the newest turns a quick tick re-projects.
pub const QUICK_TAIL: usize = 8;
/// The most one quick tick may take over a 300-turn session (unit-timed).
pub const TICK_BUDGET: Duration = Duration::from_millis(2);

/// The hashes of one session's projected turns, as last sent.
#[derive(Default)]
pub struct TurnTracker {
    hashes: HashMap<String, u64>,
    /// Turns that held a pending card at the last look: watched until settled.
    watched: HashSet<String>,
    /// Session-wide index of the first turn seeded: the Mac never held the
    /// ones before it (a kept session read from its newest turns), so one
    /// it meets later is not news.
    floor: usize,
}

fn holds_pending_card(turn: &Turn) -> bool {
    turn.blocks().iter().any(|block| ask_of(block).is_some())
}

fn hash_of(turn: &WireTurn) -> u64 {
    let mut hasher = DefaultHasher::new();
    serde_json::to_vec(turn).unwrap_or_default().hash(&mut hasher);
    hasher.finish()
}

impl TurnTracker {
    /// Start from `session` as a snapshot sends it: every turn projected and
    /// remembered. Returns the snapshot's turns.
    pub fn seed(&mut self, session: &Session) -> Vec<WireTurn> {
        self.seed_from(session, 0)
    }

    /// As [`TurnTracker::seed`], for a session whose `turns[0]` sits at
    /// `offset` in the whole session.
    pub fn seed_from(&mut self, session: &Session, offset: usize) -> Vec<WireTurn> {
        self.hashes.clear();
        self.watched.clear();
        self.floor = offset;
        session.turns.iter().map(|turn| self.look(turn).1).collect()
    }

    /// Project `turn`, remember its hash and whether it waits on the person;
    /// whether the hash changed.
    fn look(&mut self, turn: &Turn) -> (bool, WireTurn) {
        let wire = project_turn(turn);
        let hash = hash_of(&wire);
        let changed = self.hashes.insert(wire.id.clone(), hash) != Some(hash);
        if holds_pending_card(turn) {
            self.watched.insert(wire.id.clone());
        } else {
            self.watched.remove(&wire.id);
        }
        (changed, wire)
    }

    /// The changes since the last look, as session ops.
    pub fn tick(&mut self, session: &Session, full: bool) -> Vec<SessOp> {
        self.tick_from(session, 0, full)
    }

    /// As [`TurnTracker::tick`], for a session whose `turns[0]` sits at
    /// `offset`; indexes sent are session-wide.
    pub fn tick_from(&mut self, session: &Session, offset: usize, full: bool) -> Vec<SessOp> {
        let mut ops = self.gone(session, offset);
        let tail_from = session.turns.len().saturating_sub(QUICK_TAIL);
        for (index, turn) in session.turns.iter().enumerate() {
            let id = turn.id();
            if self.never_held(offset + index, id) {
                continue;
            }
            let due = full || index >= tail_from || !self.hashes.contains_key(id) || self.watched.contains(id);
            if !due {
                continue;
            }
            let (changed, wire) = self.look(turn);
            if changed {
                ops.push(SessOp::TurnUpsert { turn: wire, index: Some((offset + index) as u32) });
            }
        }
        ops
    }

    /// A turn before the floor that was never seeded: not the phone's news.
    fn never_held(&self, at: usize, id: &str) -> bool {
        at < self.floor && !self.hashes.contains_key(id)
    }

    /// Turns that left, and turns that must be sent again to keep their
    /// order, on every tick. A sent message is drawn first under the Mac's
    /// own id, then under the provider's, and the phone must hear the first
    /// one left; a turn may also be drawn ahead of turns the phone has. The
    /// phone appends a turn it has not seen, so every turn from the first
    /// new one on leaves too, and the upserts after put them back in order.
    fn gone(&mut self, session: &Session, offset: usize) -> Vec<SessOp> {
        // Turns before the floor were never held: they neither leave nor
        // count as new.
        let held_from = self.floor.saturating_sub(offset).min(session.turns.len());
        let turns = &session.turns[held_from..];
        let known = |turn: &Turn| self.hashes.contains_key(turn.id());
        let tracked = session.turns.iter().filter(|turn| known(turn)).count();
        let first_new = turns.iter().position(|turn| !known(turn));
        let inserted = first_new.is_some_and(|at| turns[at..].iter().any(known));
        let removed = self.hashes.len() > tracked;
        if !removed && !inserted {
            return Vec::new();
        }
        let present: HashSet<&str> = session.turns.iter().map(Turn::id).collect();
        let mut gone: Vec<String> = self.hashes.keys().filter(|id| !present.contains(id.as_str())).cloned().collect();
        gone.sort();
        if let Some(at) = first_new {
            gone.extend(turns[at..].iter().filter(|turn| known(turn)).map(|turn| turn.id().to_owned()));
        }
        gone.into_iter()
            .map(|id| {
                self.hashes.remove(&id);
                self.watched.remove(&id);
                SessOp::TurnRemoved { id }
            })
            .collect()
    }
}
