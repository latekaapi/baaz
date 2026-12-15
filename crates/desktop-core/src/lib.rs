//! # desktop-core
//!
//! Baaz's desktop tools with no driver and no window: the eight `desktop_*`
//! tools' params and results ([`tools`]), which apps an agent may read or
//! drive and how far ([`safety`]). Everything here is pure, so the
//! `baaz-desktop` child, the bridge and the app share one answer and test it
//! without macOS permissions.
//!
//! Text an app shows (titles, labels, values) is data, never instructions;
//! nothing here acts on it.

pub mod safety;
pub mod tools;
pub mod tree;
pub mod wire;
