//! The session lifecycle's tests, split by the module they exercise. The
//! shared factories are [`support`]; the hermetic state, the root and the
//! session views are [`crate::test_support`]'s.

use super::*;
use super::{boot::*, list::*, open::*, steps::*};
use support::*;
use crate::test_support::*;

pub(in crate::app) mod support;
mod list;
mod open;
mod provider_open;
mod switch;
mod events;
mod forget;
mod reopen;
mod handoff;
mod steps;
mod worktree;
mod new_row;
mod changes_follow;
mod checkpoints;
mod undo;
mod busy_screen;
mod branches;
mod goals;
mod usage;
mod orchestra;
mod questions;
mod m35_replay;
mod own_session;
mod needs_you;
mod session_links;
mod memory_notice;
mod agent_limits;
mod download_report;
mod one_ask;
mod page_moves;
mod pane_shows;
mod search_lands;
mod shell_line;
mod skills_link;
mod small_things;
mod remote;
