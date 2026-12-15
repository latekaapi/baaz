//! Codex's own computer use stays off beside Baaz's desktop tools: every
//! Codex child Baaz spawns carries a full-table disable for the bundled
//! `computer-use` and `cua_repl` servers, so an agent drives the person's
//! apps only through Baaz's `desktop_*` tools, behind Baaz's grants.
//!
//! Its own test binary: it points `CODEX_HOME` at an empty folder, so the
//! disables come from the bundled list alone and never from whatever this
//! machine's Codex config happens to name.

use std::path::PathBuf;

use provider_codex::{CodexAdapter, TerminalRelay};

#[test]
fn every_codex_child_spawns_with_codexs_computer_use_disabled() {
    let empty = std::env::temp_dir().join(format!("codex-home-empty-{}", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();
    std::env::set_var("CODEX_HOME", &empty);

    let with_relay = CodexAdapter::new("codex-must-never-spawn").with_home(empty.clone());
    with_relay.set_terminal_relay(TerminalRelay {
        bridge: PathBuf::from("/tmp/baaz/bin/mcp-bridge"),
        socket: PathBuf::from("/tmp/baaz/run/terminal-9.sock"),
    });
    let without_relay = CodexAdapter::new("codex-must-never-spawn").with_home(empty.clone());

    for (what, args) in [("relay", with_relay.spawn_args_for("cmd-open")), ("no relay", without_relay.spawn_args_for("cmd-open"))] {
        for server in ["computer-use", "cua_repl"] {
            let disable = format!("mcp_servers.{server}={{enabled=false,command=\"/bin/true\"}}");
            let at = args.iter().position(|a| *a == disable);
            assert!(at.is_some_and(|i| i > 0 && args[i - 1] == "-c"), "{what}: {server} is disabled: {args:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&empty);
}
