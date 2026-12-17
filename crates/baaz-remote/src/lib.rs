//! The phone companion's pure core (docs/99-build/mobile-spec.md): the
//! `baaz-remote/1` wire, the projection of Baaz's sessions onto it, the
//! stream rings, command checks, sealing, pairing and Web Push encryption.
//!
//! No gpui and no I/O: everything the Mac-side bridge does that can be pure
//! lives here, so the bridge in the app is a thin adapter, and the headless
//! `baaz-remote-sim` runs the same code.

pub mod asks;
pub mod changes;
pub mod command;
pub mod diffs;
pub mod endpoint;
pub mod fold;
pub mod notify;
pub mod pairing;
pub mod project;
pub mod push;
pub mod relay;
pub mod replay;
pub mod rows;
pub mod sas;
pub mod seal;
pub mod stream;
pub mod wire;
