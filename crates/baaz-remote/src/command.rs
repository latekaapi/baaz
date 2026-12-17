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

use crate::wire::{mode_reach, Ask, AskKind, Cmd, Controls, ErrorCode, MacMsg, Op, PlanAction, ProviderInfo, WireError, FULL_ACCESS, NAME_CAP};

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
    /// What the phone may change now: none for a session only kept.
    pub controls: Option<Controls>,
    /// The widest mode a phone may set here (the mode a session the phone
    /// starts in this project gets); none: the default mode.
    pub mode_cap: Option<String>,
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
    /// The mode a session the phone starts in this project on this
    /// provider gets: never Full access. None: the default mode.
    fn start_mode(&self, _project_id: &str, _provider: &str) -> Option<String> {
        None
    }
}

/// The mode a phone gets when the Mac names none.
const DEFAULT_MODE: &str = "onRequest";

/// Whether `mode` is one a phone may ask for, given the widest it may
/// reach: never Full access, never a mode this build does not know.
fn phone_mode(mode: &str, widest: u8) -> Result<(), Refused> {
    if mode == FULL_ACCESS {
        return Err((ErrorCode::BadRequest, "Full access is only set on the Mac"));
    }
    match mode_reach(mode) {
        None => Err((ErrorCode::BadRequest, "That mode is not offered")),
        Some(reach) if reach > widest => Err((ErrorCode::BadRequest, "That mode lets more run than a phone may allow here")),
        Some(_) => Ok(()),
    }
}

/// The reach of a mode the Mac named, or the default's.
fn reach_of(mode: Option<&str>) -> u8 {
    mode.and_then(mode_reach).filter(|reach| *reach < 3).unwrap_or(2)
}

/// The verdict on one command.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Apply it, then [`CommandGate::record`] the reply.
    Run,
    /// Refuse it with this error (already remembered as the reply).
    Refuse(WireError),
    /// A repeat: send the first reply again.
    Replay(Box<MacMsg>),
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
                Some(reply) => Verdict::Replay(Box::new(reply.clone())),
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
    if let Op::NewSession { project_id, provider: provider_id, prompt, model, effort, mode } = &cmd.op {
        if prompt.trim().is_empty() {
            return Err((ErrorCode::BadRequest, "Write a prompt first"));
        }
        let Some(provider) = mac.provider(provider_id).filter(|p| p.enabled) else {
            return Err((ErrorCode::Unsupported, "That provider is not available on this Mac"));
        };
        // Picking a model is capability-gated (rule 13).
        if model.is_some() && !provider.caps.iter().any(|c| c == "models") {
            return Err((ErrorCode::Unsupported, "That provider does not offer a choice of model"));
        }
        if let Some(model) = model {
            if !provider.models.is_empty() && !provider.models.iter().any(|m| &m.id == model) {
                return Err((ErrorCode::BadRequest, "That model is not offered"));
            }
        }
        if let Some(effort) = effort {
            if !provider.efforts.contains(effort) {
                return Err((ErrorCode::BadRequest, "That effort is not offered"));
            }
        }
        if let Some(mode) = mode {
            let cap = mac.start_mode(project_id, provider_id);
            phone_mode(mode, reach_of(cap.as_deref()))?;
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
        Op::SetModel { model, .. } => {
            let controls = live_controls(&session)?;
            controls.models.iter().any(|m| &m.id == model).then_some(()).ok_or((ErrorCode::BadRequest, "That model is not offered"))
        }
        Op::SetEffort { effort, .. } => {
            let controls = live_controls(&session)?;
            controls.efforts.contains(effort).then_some(()).ok_or((ErrorCode::BadRequest, "That effort is not offered"))
        }
        Op::SetMode { mode, .. } => {
            let controls = live_controls(&session)?;
            // Never wider than both where the session stands and what a
            // phone may start it in: a phone can narrow, or widen back up
            // to the project's own default, no further.
            let widest = reach_of(controls.mode.as_deref()).max(reach_of(session.mode_cap.as_deref().or(Some(DEFAULT_MODE))));
            phone_mode(mode, widest)?;
            controls.modes.iter().any(|m| &m.id == mode).then_some(()).ok_or((ErrorCode::BadRequest, "That mode is not offered"))
        }
        Op::SetPlan { .. } => live_controls(&session)?.plan.map(|_| ()).ok_or((ErrorCode::Unsupported, "This session's provider has no plan mode")),
        Op::Rename { name, .. } => {
            if name.chars().count() > NAME_CAP {
                Err((ErrorCode::BadRequest, "That name is too long"))
            } else if name.chars().any(unseen) {
                Err((ErrorCode::BadRequest, "A name is one line of text"))
            } else {
                Ok(())
            }
        }
        _ => Ok(()),
    }
}

/// A character a name may not hold: a control, a line or paragraph
/// separator, or one that draws nothing or reorders the text around it
/// (bidi embeddings, overrides and isolates, zero-width marks, the BOM,
/// the soft hyphen) — any of which could make a row on the Mac read as
/// another, or across two lines.
fn unseen(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
}

/// The controls of a live session, or the refusal for one only kept.
fn live_controls(session: &SessionFacts) -> Result<&Controls, Refused> {
    session.controls.as_ref().ok_or((ErrorCode::Unsupported, "Send a message to wake it, then change these"))
}
