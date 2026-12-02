//! docs/90 11.8 (F-125): Baaz's own approval for a push an agent sends
//! through Baaz's terminal tools.
//!
//! The dock's shell is not a provider's, so no provider's approval covers
//! what `terminal_run` and `terminal_send` type there. In Auto, a command
//! that sends work to a remote ([`provider::child_env::pushes_to_remote`])
//! puts up the same card a provider's ask draws, in the session that asked:
//! Once, This session or Deny. The other modes are already settled: Full
//! access asks nothing, in Ask the provider has asked for the tool call
//! itself, and Read-only refuses the tool.

use std::collections::HashMap;

use aui_protocol::{ApprovalBodyKind, ApprovalState, Block, Delta, PermissionMode};

use super::*;
use crate::providers::ExternalApproval;
use crate::terminal::service::PushReply;

/// The prefix of a Baaz push card's approval id: what tells its answer from
/// one a provider waits on.
const PUSH_PREFIX: &str = "baaz-push-";

/// What the agent hears when the person says no.
const PUSH_DENIED: &str = "the person said no to this push: nothing was typed. Ask them before trying it again.";

/// A session's pushes waiting on the person, and whether the person allowed
/// the rest. Rule 10: per session, held by its runtime only, under the lane's
/// current id; gone with the runtime, never copied to a fork or a hand-off,
/// so a reopened session asks again.
#[derive(Default)]
pub(crate) struct PushAsks {
    allowed: bool,
    waiting: HashMap<String, PushReply>,
}

impl SessionRuntime {
    /// An agent's terminal command pushes: run it, or ask first.
    pub(crate) fn ask_push(&mut self, command: &str, reply: PushReply, cx: &mut Context<Self>) {
        // A provider with no modes of its own (ACP) asks for every act tool.
        let has_modes = crate::providers::capability_state(self.provider_kind(), provider::Capability::SessionConfig).allows_attempt();
        if self.mode() != PermissionMode::OnRequest || !has_modes || self.push_asks.allowed {
            return reply(Ok(None));
        }
        let id = format!("{PUSH_PREFIX}{}", provider::new_request_id());
        let mut deny = provider::ApprovalAnswer::Deny.choice("deny");
        deny.accepts_feedback = false;
        let choices = vec![provider::ApprovalAnswer::Once.choice("once"), provider::ApprovalAnswer::ThisSession.choice("session"), deny];
        let options = provider::ApprovalOption::of_choices(&choices);
        let card = Block::Approval {
            id: id.clone(),
            tool: "terminal_run".into(),
            command: format!("Run in terminal · `{}`", command.trim()),
            reason: provider::child_env::PUSH_ASK.into(),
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
        self.push_asks.waiting.insert(id.clone(), reply);
        let headline = "Push to a remote?".to_owned();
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

    /// The person answered a Baaz push card; `false` when `approval_id` is
    /// not one, so the answer is the provider's.
    pub(super) fn decide_push(&mut self, approval_id: &str, choice: &str, cx: &mut Context<Self>) -> bool {
        if !approval_id.starts_with(PUSH_PREFIX) {
            return false;
        }
        // A second press finds nothing waiting and changes nothing.
        let Some(reply) = self.push_asks.waiting.remove(approval_id) else { return true };
        let asked = std::time::Instant::now();
        self.external_approvals.resolve(approval_id);
        cx.emit(RuntimeEvent::ApprovalDecided(approval_id.to_owned()));
        if choice == "deny" {
            self.settle_push_card(approval_id, ApprovalState::Denied, cx);
            reply(Err(PUSH_DENIED.to_owned()));
        } else {
            let for_session = choice == "session";
            self.push_asks.allowed |= for_session;
            self.settle_push_card(approval_id, ApprovalState::Approving, cx);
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
                let _ = this.update(cx, |this: &mut Self, cx| this.settle_push_card(&id, state, cx));
            })
            .detach();
        }
        cx.emit(super::SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
        true
    }

    /// The ask left without an answer (its turn ended, its task was
    /// stopped): the agent waiting on it hears that nothing was typed.
    pub(super) fn drop_push(&mut self, approval_id: &str) {
        if let Some(reply) = self.push_asks.waiting.remove(approval_id) {
            reply(Err("the turn ended before the person answered: nothing was typed".to_owned()));
        }
    }

    fn settle_push_card(&mut self, id: &str, state: ApprovalState, cx: &mut Context<Self>) {
        let Some(mut block) = self.client_block(id) else { return };
        if let Block::Approval { state: held, .. } = &mut block {
            *held = state;
        }
        let landed = self.store.apply_deltas(vec![Delta::BlockUpdated { turn_id: id.to_owned(), block_index: 0, block }]);
        self.announce_landed(&landed, cx);
    }
}
