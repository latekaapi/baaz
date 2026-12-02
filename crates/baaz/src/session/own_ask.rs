//! Baaz's own approval for what an agent sends through Baaz's terminal
//! tools (docs/90 11.8, F-125; 12.1, A-01).
//!
//! The dock's shell is the person's own: no provider's sandbox, judge or
//! approval covers what `terminal_run` and `terminal_send` type there. In
//! Auto, a command puts up the same card a provider's ask draws, in the
//! session that asked: Once, This session or Deny. "This session" answers
//! the session's later commands — and its workers' — but never a push to a
//! remote ([`provider::shell_guard::push_in`]), which has a card and a "This
//! session" of its own; one that replaces or deletes there asks every time
//! (12.2). The other modes are already settled: Full
//! access asks nothing, in Ask the provider has asked for the tool call
//! itself, and Read-only refuses the tool.

use std::collections::{HashMap, HashSet};

use aui_protocol::{ApprovalBodyKind, ApprovalState, Block, Delta, PermissionMode};

use super::*;
use crate::providers::ExternalApproval;
use crate::terminal::service::{AskKind, AskReply};
use provider::shell_guard::Push;

/// The prefix of a Baaz card's approval id: what tells its answer from one
/// a provider waits on.
const OWN_PREFIX: &str = "baaz-ask-";

/// What the agent hears when the person says no.
const DENIED: &str = "the person said no to this: nothing was typed. Ask them before trying it again.";

impl AskKind {
    /// Why it asks, on the card.
    fn reason(self) -> &'static str {
        match self {
            AskKind::Command => "Baaz's terminal is your own shell: this runs with your access to this Mac.",
            AskKind::Push(push) => push.reason(),
        }
    }

    /// Whether "This session" may answer it.
    fn lasts(self) -> bool {
        self != AskKind::Push(Push::Force)
    }

    /// The question in one line, for the row and the notification.
    fn headline(self) -> &'static str {
        match self {
            AskKind::Command => "Run a command in the terminal?",
            AskKind::Push(Push::Plain) => "Send work to a remote?",
            AskKind::Push(Push::Force) => "Replace or delete work on a remote?",
        }
    }
}

/// A session's own cards waiting on the person, and what the person allowed
/// for the rest of it. Rule 10: per session, held by its runtime only, under
/// the lane's current id; gone with the runtime, never copied to a fork or a
/// hand-off, so a reopened session asks again. A worker's ask reads its
/// lead's [`SessionRuntime::allows_terminal`]; nothing is copied to it.
#[derive(Default)]
pub(crate) struct OwnAsks {
    allowed: HashSet<AskKind>,
    waiting: HashMap<String, (AskKind, AskReply)>,
}

impl SessionRuntime {
    /// Whether the person allowed this session's terminal commands.
    pub(crate) fn allows_terminal(&self) -> bool {
        self.own_asks.allowed.contains(&AskKind::Command)
    }

    /// The mode, as a provider's notification would set it.
    #[cfg(test)]
    pub(crate) fn set_mode_for_test(&mut self, mode: PermissionMode) {
        self.store.set_mode(mode);
    }

    /// An agent's terminal command: run it, or ask first.
    /// `lead_allows`: the person allowed its lead's terminal commands, which
    /// covers a worker's.
    pub(crate) fn ask_terminal(&mut self, kind: AskKind, command: &str, lead_allows: bool, reply: AskReply, cx: &mut Context<Self>) {
        // A provider with no modes of its own (ACP) asks for every act tool.
        let has_modes = crate::providers::capability_state(self.provider_kind(), provider::Capability::SessionConfig).allows_attempt();
        let allowed = self.own_asks.allowed.contains(&kind) || (kind == AskKind::Command && lead_allows);
        if self.mode() != PermissionMode::OnRequest || !has_modes || allowed {
            return reply(Ok(None));
        }
        let id = format!("{OWN_PREFIX}{}", provider::new_request_id());
        let mut deny = provider::ApprovalAnswer::Deny.choice("deny");
        deny.accepts_feedback = false;
        let mut choices = vec![provider::ApprovalAnswer::Once.choice("once"), deny];
        if kind.lasts() {
            choices.insert(1, provider::ApprovalAnswer::ThisSession.choice("session"));
        }
        let options = provider::ApprovalOption::of_choices(&choices);
        let card = Block::Approval {
            id: id.clone(),
            tool: "terminal_run".into(),
            command: format!("Run in terminal · `{}`", command.trim()),
            reason: kind.reason().into(),
            cwd: self.workspace_path().to_owned(),
            capabilities: Vec::new(),
            scope: aui_protocol::ApprovalScope::ThisCommand,
            body_kind: ApprovalBodyKind::Command,
            state: ApprovalState::Pending,
            rule: None,
            choices,
            stages: Vec::new(),
            current_stage: None,
            badges: Default::default(),
            feedback: None,
            resolved_by: None,
        };
        let landed = self.append_client_block(&id, card);
        self.announce_landed(&landed, cx);
        self.own_asks.waiting.insert(id.clone(), (kind, reply));
        let headline = kind.headline().to_owned();
        self.inject_external_approval(
            ExternalApproval {
                id,
                session_id: self.session_id.clone(),
                provider: self.provider_kind(),
                options,
                headline: headline.clone(),
                reason: headline,
                stage_token: None,
                decision_sent: None,
            },
            cx,
        );
    }

    /// The person answered one of Baaz's own cards; `false` when `approval_id` is
    /// not one, so the answer is the provider's.
    pub(super) fn decide_own(&mut self, approval_id: &str, choice: &str, cx: &mut Context<Self>) -> bool {
        if !approval_id.starts_with(OWN_PREFIX) {
            return false;
        }
        // A second press finds nothing waiting and changes nothing.
        let Some((kind, reply)) = self.own_asks.waiting.remove(approval_id) else { return true };
        let asked = std::time::Instant::now();
        self.external_approvals.resolve(approval_id);
        cx.emit(RuntimeEvent::ApprovalDecided(approval_id.to_owned()));
        if choice == "deny" {
            self.settle_own_card(approval_id, ApprovalState::Denied, cx);
            reply(Err(DENIED.to_owned()));
        } else {
            let for_session = choice == "session" && kind.lasts();
            if for_session {
                self.own_asks.allowed.insert(kind);
            }
            self.settle_own_card(approval_id, ApprovalState::Approving, cx);
            // The card settles with what the command did.
            let (done, exit) = futures::channel::oneshot::channel();
            reply(Ok(Some(done)));
            let id = approval_id.to_owned();
            cx.spawn(async move |this, cx| {
                let exit_code = exit.await.unwrap_or(1);
                let duration_ms = u64::try_from(asked.elapsed().as_millis()).unwrap_or(u64::MAX);
                let state = match for_session {
                    true => ApprovalState::AllowedForSession { exit_code, duration_ms },
                    false => ApprovalState::AllowedOnce { exit_code, duration_ms },
                };
                let _ = this.update(cx, |this: &mut Self, cx| this.settle_own_card(&id, state, cx));
            })
            .detach();
        }
        cx.emit(super::SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
        // "This session" answers the same question already waiting beside it.
        if choice == "session" && kind.lasts() {
            let same: Vec<String> = self.own_asks.waiting.iter().filter(|(_, (other, _))| *other == kind).map(|(id, _)| id.clone()).collect();
            for id in same {
                self.decide_own(&id, "session", cx);
            }
        }
        true
    }

    /// The ask left without an answer (its turn ended, its task was
    /// stopped): the agent waiting on it hears that nothing was typed.
    pub(super) fn drop_own(&mut self, approval_id: &str) {
        if let Some((_, reply)) = self.own_asks.waiting.remove(approval_id) {
            reply(Err("the turn ended before the person answered: nothing was typed".to_owned()));
        }
    }

    fn settle_own_card(&mut self, id: &str, state: ApprovalState, cx: &mut Context<Self>) {
        let Some(mut block) = self.client_block(id) else { return };
        if let Block::Approval { state: held, .. } = &mut block {
            *held = state;
        }
        let landed = self.store.apply_deltas(vec![Delta::BlockUpdated { turn_id: id.to_owned(), block_index: 0, block }]);
        self.announce_landed(&landed, cx);
    }
}

impl crate::app::Harness {
    /// docs/90 12.1: an agent's terminal command, asked in the session that
    /// sent it. A worker's goes through when the person allowed its lead's
    /// (or the lead's own lead's).
    pub(crate) fn terminal_ask(&mut self, ask: crate::terminal::service::TerminalAsk, cx: &mut Context<Self>) {
        let runtime = |session: &str, cx: &gpui::App| self.registry.find_runtime(self.active.as_ref(), session, cx);
        let Some(caller) = runtime(&ask.session, cx) else {
            return (ask.reply)(Err("this session is not open in Baaz, so nobody can be asked about the command".to_owned()));
        };
        let leads = std::iter::successors(self.terminal_service.worker_lead(&ask.session), |lead| self.terminal_service.worker_lead(lead));
        let lead_allows = leads.take(baaz_core::tasks::MAX_DEPTH as usize).any(|lead| runtime(&lead, cx).is_some_and(|rt| rt.read(cx).allows_terminal()));
        caller.update(cx, |rt, cx| rt.ask_terminal(ask.kind, &ask.command, lead_allows, ask.reply, cx));
    }
}
