//! The session lifecycle, split along its seams: listing ([`list`]),
//! opening and parking ([`open`]), provider-lane opens ([`provider_open`]),
//! the replace state machine ([`switch`]), the session-event sink
//! ([`events`]), handoffs ([`handoff`]), a session's worktree
//! ([`worktree`]), the new-session row's folder picker and worktree
//! toggle ([`new_row`]), Undo's confirm and toast ([`undo`]) and the scripted
//! run's glue ([`steps`]).
//!
//! Every file is part of [`Harness`]; see [`crate::app`] for what the
//! entity owns.

use super::*;

mod boot;
mod list;
mod open;
mod provider_open;
mod switch;
mod events;
mod handoff;
mod worktree;
mod new_row;
mod kept_drafts;
mod undo;
#[cfg(feature = "probe")]
mod steps;

pub(crate) use baaz_core::lifecycle::HandoffState;
pub(crate) use kept_drafts::KeptDrafts;
/// The open/switch/replace state machine ([`baaz_core::lifecycle`]) over
/// this app's drafts.
pub(crate) type OpenState = baaz_core::lifecycle::OpenState<crate::session::Draft>;

/// Named from outside the app module: the parked-MRU rule the registry
/// applies and the step drain the login script shares.
pub(crate) use open::evict_parked;
pub(crate) use provider_open::names_the_default;
#[cfg(feature = "probe")]
pub(crate) use steps::drain_steps;

#[cfg(feature = "probe")]
#[cfg(test)]
pub(in crate::app) mod tests;
