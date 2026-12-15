//! Command checks (spec §1.1 "Rules"): everything the Mac verifies before a
//! phone's command reaches a runtime verb.
//!
//! The Mac is the source of truth: an answer to a card that is no longer
//! pending is refused `ask_settled` ("Answered on the Mac"). Commands are
//! deduplicated by `cmd_id` over the last [`DEDUPE`] ids (a repeat gets the
//! first reply again, never a second run), refused `stale_command` outside
//! [`PAST_WINDOW`] / [`FUTURE_SKEW`] of the Mac's clock, and capability-gated
//! ops follow the session provider's capabilities (rule 13).

use std::collections::{HashMap, VecDeque};

use crate::wire::{Ask, AskKind, Cmd, ErrorCode, MacMsg, Op, PlanAction, ProviderInfo, WireError};

/// How many recent `cmd_id`s the Mac remembers.
pub const DEDUPE: usize = 1024;
/// The oldest a command may be, ms.
pub const PAST_WINDOW: u64 = 10 * 60 * 1000;
/// How far ahead of the Mac's clock a command may be, ms.
pub const FUTURE_SKEW: u64 = 2 * 60 * 1000;

/// What the Mac knows of one session, for checking a command.
#[derive(Clone, Debug, Default)]
pub struct SessionFacts {
    /// Capability-gated ops the session's provider supports (`plan`, `stop`).
    pub caps: Vec<String>,
    /// The session's pending asks, read from its cards now.
    pub asks: Vec<Ask>,
}

/// What the Mac knows, for checking commands: the bridge answers from the
/// app, the sim from its scripted sessions.
pub trait MacView {
    /// The session, when the Mac has it (live or stored).
    fn session(&self, sid: &str) -> Option<SessionFacts>;
    /// Whether the project's folder exists; `None` for an unknown project.
    fn project_folder_exists(&self, project_id: &str) -> Option<bool>;
    /// The provider, when the Mac lists it.
    fn provider(&self, id: &str) -> Option<ProviderInfo>;
}

/// The verdict on one command.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Apply it, then [`CommandGate::record`] the reply.
    Run,
    /// Refuse it with this error (already remembered as the reply).
    Refuse(WireError),
    /// A repeat: send the first reply again.
    Replay(MacMsg),
}

/// Remembers recent commands and checks new ones.
#[derive(Default)]
pub struct CommandGate {
    /// `cmd_id` → the reply sent, `None` while the command runs.
    seen: HashMap<String, Option<MacMsg>>,
    order: VecDeque<String>,
}

impl CommandGate {
    /// Check `cmd` at `now` (ms, the Mac's clock) against what `mac` knows.
    pub fn check(&mut self, cmd: &Cmd, now: u64, mac: &dyn MacView) -> Verdict {
        if let Some(reply) = self.seen.get(&cmd.cmd_id) {
            return match reply {
                Some(reply) => Verdict::Replay(reply.clone()),
                None => Verdict::Refuse(refusal(cmd, ErrorCode::Duplicate, "Already running")),
            };
        }
        let verdict = match judge(cmd, now, mac) {
            Ok(()) => Verdict::Run,
            Err((code, message)) => Verdict::Refuse(refusal(cmd, code, message)),
        };
        let reply = match &verdict {
            Verdict::Refuse(error) => Some(MacMsg::Error(error.clone())),
            _ => None,
        };
        self.remember(&cmd.cmd_id, reply);
        verdict
    }

    /// Remember the reply sent for a command that ran.
    pub fn record(&mut self, cmd_id: &str, reply: MacMsg) {
        self.remember(cmd_id, Some(reply));
    }

    fn remember(&mut self, cmd_id: &str, reply: Option<MacMsg>) {
        if self.seen.insert(cmd_id.to_owned(), reply).is_none() {
            self.order.push_back(cmd_id.to_owned());
            while self.order.len() > DEDUPE {
                if let Some(old) = self.order.pop_front() {
                    self.seen.remove(&old);
                }
            }
        }
    }
}

fn refusal(cmd: &Cmd, code: ErrorCode, message: &str) -> WireError {
    WireError { cmd_id: Some(cmd.cmd_id.clone()), code, message: message.to_owned() }
}

type Refused = (ErrorCode, &'static str);

fn judge(cmd: &Cmd, now: u64, mac: &dyn MacView) -> Result<(), Refused> {
    // Saturating: `issued_at` is the phone's number and must not overflow.
    if cmd.issued_at.saturating_add(PAST_WINDOW) < now || cmd.issued_at > now.saturating_add(FUTURE_SKEW) {
        return Err((ErrorCode::StaleCommand, "This command is too old"));
    }
    if let Op::NewSession { project_id, provider, prompt, model } = &cmd.op {
        if prompt.trim().is_empty() {
            return Err((ErrorCode::BadRequest, "Write a prompt first"));
        }
        let Some(provider) = mac.provider(provider).filter(|p| p.enabled) else {
            return Err((ErrorCode::Unsupported, "That provider is not available on this Mac"));
        };
        // Picking a model is capability-gated (rule 13).
        if model.is_some() && !provider.caps.iter().any(|c| c == "models") {
            return Err((ErrorCode::Unsupported, "That provider does not offer a choice of model"));
        }
        return match mac.project_folder_exists(project_id) {
            None => Err((ErrorCode::BadRequest, "Unknown project")),
            Some(false) => Err((ErrorCode::FolderGone, "The project's folder is gone")),
            Some(true) => Ok(()),
        };
    }
    let Some(sid) = cmd.op.sid() else { return Err((ErrorCode::Unsupported, "This Mac cannot do that")) };
    let Some(session) = mac.session(sid) else { return Err((ErrorCode::UnknownSession, "That session is gone")) };
    if let Some(cap) = cmd.op.capability() {
        if !session.caps.iter().any(|c| c == cap) {
            return Err((ErrorCode::Unsupported, "This session's provider cannot do that"));
        }
    }
    let pending = |ask_id: &str, kind: AskKind| -> Result<Ask, Refused> {
        let ask = session.asks.iter().find(|a| a.id == ask_id).ok_or((ErrorCode::AskSettled, "Answered on the Mac"))?;
        if ask.kind != kind {
            return Err((ErrorCode::BadRequest, "That card asks something else"));
        }
        Ok(ask.clone())
    };
    match &cmd.op {
        Op::Send { text, .. } if text.trim().is_empty() => Err((ErrorCode::BadRequest, "Write a message first")),
        Op::Decide { ask_id, choice, .. } => {
            let ask = pending(ask_id, AskKind::Approval)?;
            if ask.options.iter().any(|o| &o.choice == choice) {
                Ok(())
            } else {
                Err((ErrorCode::BadRequest, "That card does not offer this answer"))
            }
        }
        Op::Answer { ask_id, selected, .. } => {
            let ask = pending(ask_id, AskKind::Question)?;
            let in_range = !selected.is_empty() && selected.iter().all(|&i| i < ask.choices.len());
            if in_range && (ask.multi || selected.len() == 1) {
                Ok(())
            } else {
                Err((ErrorCode::BadRequest, "Pick one of the offered choices"))
            }
        }
        Op::Plan { action: PlanAction::Unknown, .. } => Err((ErrorCode::BadRequest, "Accept or reject the plan")),
        Op::Plan { ask_id, .. } => pending(ask_id, AskKind::Plan).map(|_| ()),
        _ => Ok(()),
    }
}
