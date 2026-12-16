//! The phone companion on the Mac: the relay socket ([`transport`]) and
//! what the Mac keeps for its phones ([`store`]), when it pushes to them
//! ([`push`]).
//! The bridge that serves sessions to paired phones builds on it.

pub(crate) mod bridge;
pub(crate) mod devices;
pub(crate) mod live;
pub(crate) mod push;
pub(crate) mod store;
pub(crate) mod transport;
