//! The phone companion on the Mac: the relay socket ([`transport`]) and
//! what the Mac keeps for its phones ([`store`]).
//! The bridge that serves sessions to paired phones builds on it.

pub(crate) mod store;
pub(crate) mod transport;
