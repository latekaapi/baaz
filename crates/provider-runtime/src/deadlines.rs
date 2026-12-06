//! Deadlines shared by provider processes and their callers.
use std::time::Duration;
/// Discovering the installed CLI's version.
pub const VERSION: Duration = Duration::from_secs(8);
/// Waiting for an interactive control write or confirmation.
pub const CONTROL: Duration = Duration::from_secs(10);
/// A Codex app-server request.
pub const APP_SERVER: Duration = Duration::from_secs(120);
/// A shared Muse server request.
pub const SHARED_SERVER: Duration = Duration::from_secs(180);
/// Waiting for one last stderr line on exit.
pub const STDERR: Duration = Duration::from_millis(400);
/// Waiting for stderr when the exit card includes a multi-line excerpt.
pub const EXIT_EXCERPT: Duration = Duration::from_millis(500);
/// Waiting for the interrupt frame to reach the pipe.
pub const INTERRUPT_WRITE: Duration = Duration::from_millis(250);
/// Time budget for an interactive interrupt response.
pub const INTERRUPT_REPLY: Duration = Duration::from_millis(750);
/// One shared deadline for hanging up every lane at quit.
pub const QUIT: Duration = Duration::from_secs(3);


/// Initial ACP handshake.
pub const ACP_INITIALIZE: Duration = Duration::from_secs(60);
/// Collecting the last line after a failed ACP handshake.
pub const HANDSHAKE_STDERR: Duration = Duration::from_millis(300);
/// Grace for a Claude turn to settle after accepting its interrupt.
pub const TURN_SETTLE: Duration = Duration::from_millis(1500);
/// Waiting for the Read-only MCP layer to settle.
pub const MCP_LAYER: Duration = Duration::from_secs(3);
/// The first usage reading after opening a Codex child.
pub const USAGE: Duration = Duration::from_secs(10);
