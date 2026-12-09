//! `provider` — the neutral vocabulary between the app and any agent.
//!
//! Adapters translate **into** this vocabulary, not the reverse: the render
//! direction ([`aui_protocol::Delta`]) was already neutral, and this crate
//! adds the missing command direction and lifecycle. Nothing here may name
//! a provider's wire — no method name, type, field, or capability string
//! carries one — so a second adapter never has to emit the first vendor's
//! shapes to be usable.
//!
//! The crate depends on `aui-protocol` for the render model and identity,
//! plus `crossbeam-channel` for the event stream (the same competing-
//! consumer receiver the transports already use), and on
//! `provider-runtime` for the process layer every adapter shares
//! (re-exported as [`runtime`]). Anything else — in particular any wire
//! crate — fails the dependency test in `tests/`.
//!
//! # Blocking, not async
//!
//! [`ProviderAdapter`] is object-safe and blocking: the app runs commands
//! on its background executor and events through a forwarding thread, so an
//! async trait would buy nothing, and `async fn` is not object-safe without
//! a helper crate.
//!
//! # Saying no
//!
//! A provider that cannot do something answers [`ProviderError::Unsupported`]
//! naming the capability. "Not supported" cannot be spelled as success:
//! [`Provider::send`] returns `Result<Ack, ProviderError>`, and the refusal
//! is enforced there — mechanically, before any adapter code runs — rather
//! than left to each adapter's good behaviour.
//!
//! The declared side of the same promise is [`CapabilitySet`]: what the
//! provider says it can do before the app asks, so a button that cannot
//! work is not offered in the first place.
//!
//! The application holds a [`Provider`], never a bare
//! `Box<dyn ProviderAdapter>`: the wrapper is the seam as far as any caller
//! is concerned.

#![deny(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

mod ack;
pub mod added_mcp;
mod approval;
pub mod billing;
pub mod bridge_token;
mod capability;
pub mod child_env;
pub mod shell_guard;
pub mod skill_switches;
mod command;
pub use provider_runtime::env_path;
mod error;
mod event;
pub mod facts;
pub mod note;
pub mod open_shim;
pub mod output_filter;
pub mod plan;
mod read_only;
pub mod registry;
pub mod scripted;
pub mod step;
mod traits;
pub mod usage;
pub mod version;

pub use ack::{AccountLane, Ack, LoginOutcome, ModelSummary, PendingApproval, PendingQuestion, SessionSummary};
pub use approval::{ApprovalAnswer, ApprovalOption};
pub use billing::BillingMode;
pub use aui_protocol::Delta;
pub use capability::{Capability, CapabilitySet, CapabilityState};
pub use command::{Command, ForkSource, ProviderId, QuestionAnswer, SubmissionPart};
pub use crossbeam_channel::Receiver;
pub use error::{ProviderError, Refusal, RefusalHint, Severity};
pub use event::{ControlNoticeKind, ProviderEvent};
pub use read_only::ReadOnly;
pub use registry::{
    ConfiguredMcp, McpListing, McpServer, ModeDescriptor, PlanMode, ProviderDescriptor, ProviderFactory, ProviderRegistry, ProviderTrait, Registration,
    Replay, SessionSpawn, SharedChild, SharedChildState, SharedStart, StoredSessions, UnknownProvider,
};
pub use traits::{ConnectInfo, Handshake, Provider, ProviderAdapter, ProviderConnection, SessionMode, SessionModes, STDERR_TAIL_LINES};
pub use provider_runtime::StderrTail;
/// The process runtime every adapter stands on: spawn, group kill, the pid
/// ledger, the line reader, the stdin writer, the request map, the pump.
pub use provider_runtime as runtime;
/// Spawning in a new session without forking (see
/// [`runtime::session_spawn`]).
pub use provider_runtime::session_spawn;
/// One line folded without taking the pump down (see [`runtime::guard`]).
pub use provider_runtime::guard;
pub use usage::{window_label, UsageReport, UsageWindow};
pub use version::{compare_versions, parse_version, version_at_least};

/// A fresh client-minted request id: the idempotency handle a command
/// carries (`request_id`), time-ordered (UUID v7), so the greatest id is the
/// latest request.
pub fn new_request_id() -> String {
    uuid::Uuid::now_v7().to_string()
}
