//! `provider-runtime` — the process layer every provider adapter stands on.
//!
//! The adapters share these primitives for starting and supervising child
//! processes and communicating over stdio.
//!
//! - [`ChildProcess`] spawns in a new session through [`session_spawn`]
//!   (never `pre_exec`), kills the whole group — SIGTERM, SIGKILL after a
//!   bound, then reap — and records itself in the pid [`ledger`] that the
//!   next launch sweeps;
//! - [`LineReader`] reads lines lossily with an 8 MB cap;
//! - [`StdinWriter`] owns a child's stdin on one thread;
//! - [`StderrTail`] keeps the child's last stderr lines;
//! - [`RequestMap`] holds requests in flight, each with its own deadline;
//! - [`pump`] runs a stdout reader with every line under [`guard`];
//! - [`RespawnBackoff`] paces respawns of a crashing shared child;
//! - [`LockOrRecover`] takes a mutex a panic poisoned.
//!
//! # Why a crate of its own
//!
//! The runtime depends only on OS and channel primitives. Keeping it
//! independent lets the provider seam and adapters share it.
//! `provider` re-exports it as `provider::runtime`.

#![deny(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

// Baaz is a macOS app: the runtime spawns through `posix_spawn` with
// `POSIX_SPAWN_SETSID` and reads the process table through `proc_pidinfo`,
// and keeps no fallback for any other system.
#[cfg(not(target_os = "macos"))]
compile_error!("provider-runtime (and so Baaz) builds for macOS only");

pub mod account;
mod backoff;
pub mod env_path;
pub mod launch_env;
pub mod deadlines;
pub mod guard;
pub mod helper_seal;
pub mod ledger;
mod lines;
mod locks;
mod process;
pub mod probe;
pub mod run;
pub mod pump;
mod requests;
mod rpc;
pub use rpc::{ChildOwner, ChildState, Interrupt, InterruptHandle, RpcChild, exit_sentence};
pub mod session_spawn;
pub mod stderr_tail;
mod stdin;

pub use backoff::{Respawn, RespawnBackoff};
pub use lines::{Line, LineFault, LineReader, LINE_CAP};
pub use locks::LockOrRecover;
pub use process::{end_groups, foreground_group, interrupt_group, start_time, ChildProcess, Exit, Identity, Spawned, TERM_GRACE};
pub use requests::{RequestMap, Unanswered, Waiter};
pub use stderr_tail::{StderrTail, STDERR_TAIL_LINES};
pub use stdin::{PendingWrite, StdinWriter};
