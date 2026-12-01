//! Plan mode: client-side, and flagged as such (spec §3.1).
//!
//! MSP has no plan mode. What Muse has is a **skill** called `plan`, and a
//! probe settled how it is reached: sending the literal text
//! `/plan <prompt>` as an ordinary `turn/start` text part makes the server read
//! the skill and answer in its shape. The evidence, from one real `meta` turn
//! (`fixtures/msp/transcript-plan-probe.jsonl`):
//!
//! ```text
//! item/started   toolCall read_skill {"name":"bundled:plan"}
//! item/completed agentMessage "**Plan:** Print `hello` to stdout … Reply
//!                              Approve, Request changes, or Cancel."
//! ```
//!
//! So plan mode sends [`prefix`]ed text with `displayText` set to what the
//! person typed, and puts the session in `denyUnmatched` for the duration.
//! [`PREAMBLE`] is the fallback the spec named for the case where the skill did
//! **not** fire; it stays because it is the only thing that would still work if
//! a later Muse build drops the skill, and [`PREAMBLE_ENV`] is how to reach it
//! without a rebuild.

/// What plan mode prefixes the model-visible text with.
///
/// The `/plan` slash form, because the probe proved the skill fires on it.
pub const PLAN_COMMAND: &str = "/plan ";

/// The fallback preamble, used only if the skill stops firing.
pub const PREAMBLE: &str = "Create a grounded, decision-complete plan for the request below, then \
stop and wait for approval. Do not edit files or run commands that change state.\n\n";

/// The environment escape hatch: set it to use [`PREAMBLE`] instead of the
/// slash form, for the day a Muse build stops shipping the skill.
pub const PREAMBLE_ENV: &str = "BAAZ_PLAN_PREAMBLE";

/// Whether [`PREAMBLE_ENV`] is set. Read once (finding `support-17`): the
/// variable cannot change mid-run, and the old code paid an environment
/// lookup on every prompt sent in plan mode.
fn preamble_env_set() -> bool {
    static SET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SET.get_or_init(|| std::env::var_os(PREAMBLE_ENV).is_some())
}

/// The model-visible text for a prompt sent in plan mode.
///
/// The slash form, because the probe proved the skill fires on it; the preamble
/// form under [`PREAMBLE_ENV`], because it is the only thing that would still
/// work without the skill and a fallback nobody can reach is not a fallback.
pub fn prefix(text: &str) -> String {
    if preamble_env_set() {
        format!("{PREAMBLE}{text}")
    } else {
        format!("{PLAN_COMMAND}{text}")
    }
}

/// What Accept sends once the person approves the plan.
pub const ACCEPT_PROMPT: &str = "Implement the plan above.";

/// Turn a plan reply into the steps and section labels a `Block::Plan`
/// renders: the seam's one parser (docs/90 7.5 moved it there, so Claude
/// Code's own plan card and this Muse path read a plan the same way).
pub use provider::plan::steps;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slash_form_is_what_the_probe_proved() {
        assert_eq!(prefix("do the thing"), "/plan do the thing");
    }

    #[test]
    fn the_preamble_is_a_full_sentence_before_the_prompt() {
        assert!(PREAMBLE.ends_with("\n\n"));
        assert!(PREAMBLE.starts_with("Create a grounded"));
    }
}
