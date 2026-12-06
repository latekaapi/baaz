//! The scrubbed environment every provider child spawns with.
//!
//! A Baaz launched from inside a Claude desktop agent session inherits that
//! session's env (`CLAUDE_CODE_ENTRYPOINT=claude-desktop`,
//! `CLAUDE_CODE_SESSION_ID`, the messaging socket, …) and — because every
//! spawn used to inherit everything but `PATH` — passed it on: Baaz's Claude
//! children stamped their transcripts as the desktop's own. Every child Baaz
//! spawns (claude, codex app-server, muse serve, probes, terminal PTY
//! shells) goes through this scrub.
//!
//! What goes:
//!
//! * `CLAUDECODE`, every `CLAUDE_CODE_*`, every `CLAUDE_AGENT_SDK_*`,
//!   `CLAUDE_PID`, `CLAUDE_EFFORT` — always;
//! * `ANTHROPIC_BASE_URL` — only when Baaz's own env had
//!   `CLAUDE_CODE_ENTRYPOINT` set, i.e. Baaz itself runs under a desktop
//!   agent and the inherited value is the desktop's, not the owner's. An
//!   owner-set value on a plain launch survives.
//!
//! [`should_scrub`] is the pure predicate — unit-tested here.
//! [`scrub_command`] applies it to a [`std::process::Command`] (which cannot
//! enumerate removals by prefix, so the parent env is read at apply time).
//! [`scrub_overrides`] covers the one spawn surface that cannot carry
//! removals: the terminal PTY (whose config only adds vars). `muse serve`
//! rides `provider_muse::client`'s `spawn_with_env` with [`scrubbed_removals`].
//!
//! Nothing here touches the process environment: the "launched under a
//! desktop agent" fact is captured once ([`startup_had_entrypoint`]) and
//! every child carries its own `env_remove`s. A concurrent spawn therefore
//! never observes a half-scrubbed process env.

use std::sync::OnceLock;

/// Whether `name` must be removed from a provider child's environment.
///
/// `parent_had_entrypoint` is whether Baaz's own env had
/// `CLAUDE_CODE_ENTRYPOINT` set — the only condition that also removes
/// `ANTHROPIC_BASE_URL`. Pure: tests drive this directly, never the
/// process env.
pub fn should_scrub(name: &str, parent_had_entrypoint: bool) -> bool {
    if name == "CLAUDECODE" || name == "CLAUDE_PID" || name == "CLAUDE_EFFORT" {
        return true;
    }
    if name.starts_with("CLAUDE_CODE_") || name.starts_with("CLAUDE_AGENT_SDK_") {
        return true;
    }
    if name == "ANTHROPIC_BASE_URL" {
        return parent_had_entrypoint;
    }
    false
}

/// Whether Baaz was launched under a desktop agent session, captured once
/// for the whole process: the first call reads `CLAUDE_CODE_ENTRYPOINT`
/// and every later call replays that answer. Call [`capture_startup_entrypoint`]
/// on the startup path (before any thread spawns) so the capture lands
/// early; even without that call the value is right, because nothing in
/// Baaz ever mutates these vars after launch — [`OnceLock`] only freezes
/// the answer against future writers.
///
/// An inherited `ANTHROPIC_BASE_URL` is the desktop's (and goes too) only
/// when this is true.
pub fn startup_had_entrypoint() -> bool {
    static STARTUP_ENTRYPOINT: OnceLock<bool> = OnceLock::new();
    *STARTUP_ENTRYPOINT.get_or_init(|| std::env::var_os("CLAUDE_CODE_ENTRYPOINT").is_some())
}

/// Capture the launch fact behind [`startup_had_entrypoint`] now, on the
/// startup path before any thread spawns. Idempotent: a second call (or
/// the lazy first [`startup_had_entrypoint`]) keeps the first answer.
pub fn capture_startup_entrypoint() {
    let _ = startup_had_entrypoint();
}

/// The scrubbed names among `names`, for an explicit entrypoint flag.
/// Pure: tests drive this directly with fixed name lists, never the
/// process env. Sorted, so builders produce deterministic removals.
pub fn removals_for<'a>(
    names: impl Iterator<Item = &'a str>,
    parent_had_entrypoint: bool,
) -> Vec<String> {
    let mut out: Vec<String> = names
        .filter(|name| should_scrub(name, parent_had_entrypoint))
        .map(str::to_owned)
        .collect();
    out.sort();
    out
}

/// Every scrubbed var present in this process's env, for an explicit
/// entrypoint flag. Reads the parent env (never writes it) so a
/// [`std::process::Command`] — which cannot enumerate removals by prefix
/// — can carry one `env_remove` per entry.
pub fn scrubbed_removals_for(parent_had_entrypoint: bool) -> Vec<String> {
    let mut names = Vec::new();
    for (key, _) in std::env::vars_os() {
        let Some(key) = key.to_str() else { continue };
        names.push(key.to_owned());
    }
    removals_for(names.iter().map(String::as_str), parent_had_entrypoint)
}

/// Every scrubbed var present in this process's env, with the entrypoint
/// captured at startup ([`startup_had_entrypoint`]). Hand these to a
/// `Command` as `env_remove`s, or to `provider_muse::client`'s `spawn_with_env`.
pub fn scrubbed_removals() -> Vec<String> {
    scrubbed_removals_for(startup_had_entrypoint())
}

/// Remove every scrubbed inherited var from `command`'s environment, with
/// the entrypoint captured at startup. `PATH` (and every other var) is
/// untouched, and so is this process's env: the removals live on the
/// child's `Command`, never as a process-global mutation. Returns the
/// removed names, so tests can assert a built `Command` carries them
/// (see [`std::process::Command::get_envs`]).
pub fn scrub_command(command: &mut std::process::Command) -> Vec<String> {
    let removed = scrubbed_removals();
    for name in &removed {
        command.env_remove(name);
    }
    removed
}

/// The scrub as explicit blank values, for the one spawn surface that can
/// only set, never remove: the terminal PTY config. One `(name, "")` per
/// scrubbed var present in this process's env, sorted by name. Empty is
/// falsy for the node CLIs that read these, so a blanked var behaves as
/// unset; the Baaz homes are deliberately absent here — PTY shells keep
/// the owner's own homes, only the inherited desktop vars go.
pub fn scrub_overrides() -> Vec<(String, String)> {
    scrub_overrides_for(startup_had_entrypoint())
}

/// [`scrub_overrides`] for an explicit entrypoint flag. The PTY tests
/// drive this directly; production uses the startup-captured flag.
pub fn scrub_overrides_for(parent_had_entrypoint: bool) -> Vec<(String, String)> {
    scrubbed_removals_for(parent_had_entrypoint)
        .into_iter()
        .map(|name| (name, String::new()))
        .collect()
}


/// Make a provider command with its login PATH and the per-child environment scrub.
pub fn child_command(program: impl AsRef<std::path::Path>) -> std::process::Command {
    let program = program.as_ref();
    let mut command = std::process::Command::new(program);
    command.env("PATH", crate::env_path::child_path_for(program));
    scrub_command(&mut command);
    command
}
