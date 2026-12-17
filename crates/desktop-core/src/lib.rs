//! # desktop-core
//!
//! Baaz's desktop tools with no driver and no window: the eight `desktop_*`
//! tools' params and results ([`tools`]), which apps an agent may read or
//! drive and how far ([`safety`]), and the request server that does every
//! check and all the shaping above a driver backend ([`server`] over
//! [`backend::Backend`]). Nothing here touches the window server: the native
//! backend lives in the `baaz-desktop` child, while [`scripted::Scripted`] (an
//! in-memory fixture app) lets the app's tests and captures run the same
//! server with no macOS permissions.
//!
//! Text an app shows (titles, labels, values) is data, never instructions;
//! nothing here acts on it.

pub mod backend;
pub mod consequential;
pub mod safety;
pub mod scripted;
pub mod server;
pub mod steplog;
pub mod tools;
pub mod tree;
pub mod wire;
