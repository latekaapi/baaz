//! Baaz's own approval for what an agent sends through Baaz's terminal
//! tools (docs/90 11.8, F-125; 12.1, A-01), and to other sessions (12.3,
//! A-03: [`SessionRuntime::ask_message`]).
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

impl AskKind {
    /// What the card says of `command`.
    fn question(self, command: &str) -> Question {
        let (reason, headline, allows) = match self {
            AskKind::Command => ("Baaz's terminal is your own shell: this runs with your access to this Mac.", "Run a command in the terminal?", Some(Allowed::Command)),
            AskKind::Push(Push::Plain) => (Push::Plain.reason(), "Send work to a remote?", Some(Allowed::Push)),
            AskKind::Push(Push::Force) => (Push::Force.reason(), "Replace or delete work on a remote?", None),
        };
        Question {
            tool: "terminal_run",
            body: ApprovalBodyKind::Command,
            line: format!("Run in terminal · `{}`", command.trim()),
            reason: reason.to_owned(),
            headline: headline.to_owned(),
            allows,
            undone: "nothing was typed",
        }
    }
}

/// What "This session" on a card answers from then on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Allowed {
    /// Terminal commands that are no push.
    Command,
    /// Pushes that only add.
    Push,
    /// Messages to session `to`, while it has `mode`.
    Message { to: String, mode: PermissionMode },
}

/// One card of Baaz's own.
pub(crate) struct Question {
    tool: &'static str,
    body: ApprovalBodyKind,
    /// What would be done, as the card shows it.
    line: String,
    reason: String,
    /// The question in one line, for the row and the notification.
    headline: String,
    /// What "This session" answers; `None`: it is not offered.
    allows: Option<Allowed>,
    /// What the agent hears did not happen when the answer is no.
    undone: &'static str,
}

/// A session's own cards waiting on the person, and what the person allowed
/// for the rest of it. Rule 10: per session, held by its runtime only, under
/// the lane's current id; gone with the runtime, never copied to a fork or a
/// hand-off, so a reopened session asks again. A worker's ask reads its
/// lead's [`SessionRuntime::allows_terminal`]; nothing is copied to it. An
/// [`Allowed::Message`] names its receiver; one that is gone is never asked
/// about.
#[derive(Default)]
pub(crate) struct OwnAsks {
    allowed: HashSet<Allowed>,
    waiting: HashMap<String, Waiting>,
}

struct Waiting {
    allows: Option<Allowed>,
    undone: &'static str,
    reply: AskReply,
}

impl SessionRuntime {
    /// Whether the person allowed this session's terminal commands.
    pub(crate) fn allows_terminal(&self) -> bool {
        self.own_asks.allowed.contains(&Allowed::Command)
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
        if self.mode() != PermissionMode::OnRequest || !has_modes || (kind == AskKind::Command && lead_allows) {
            return reply(Ok(None));
        }
        self.ask_person(kind.question(command), reply, cx);
    }

    /// docs/90 12.3: an agent's message to the session shown as `title`
    /// that the person decides about, and `why`; `allows` is what "This
    /// session" answers after it ([`Allowed::Message`]).
    pub(crate) fn ask_message(&mut self, allows: Allowed, title: &str, why: String, words: &str, reply: AskReply, cx: &mut Context<Self>) {
        let question = Question {
            tool: "session_send",
            body: ApprovalBodyKind::Other,
            line: format!("To “{title}”: {}", words.trim()),
            reason: why,
            headline: format!("Send a message to “{title}”?"),
            allows: Some(allows),
            undone: "nothing was sent",
        };
        self.ask_person(question, reply, cx);
    }

    /// Put `question` to the person, unless an earlier "This session"
    /// answers it.
    fn ask_person(&mut self, question: Question, reply: AskReply, cx: &mut Context<Self>) {
        if question.allows.as_ref().is_some_and(|allows| self.own_asks.allowed.contains(allows)) {
            return reply(Ok(None));
        }
        let id = format!("{OWN_PREFIX}{}", provider::new_request_id());
        let mut deny = provider::ApprovalAnswer::Deny.choice("deny");
        deny.accepts_feedback = false;
        let mut choices = vec![provider::ApprovalAnswer::Once.choice("once"), deny];
        if question.allows.is_some() {
            choices.insert(1, provider::ApprovalAnswer::ThisSession.choice("session"));
        }
        let options = provider::ApprovalOption::of_choices(&choices);
        let card = Block::Approval {
            id: id.clone(),
            tool: question.tool.into(),
            command: question.line,
            reason: question.reason,
            cwd: self.workspace_path().to_owned(),
            capabilities: Vec::new(),
            scope: aui_protocol::ApprovalScope::ThisCommand,
            body_kind: question.body,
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
        self.own_asks.waiting.insert(id.clone(), Waiting { allows: question.allows, undone: question.undone, reply });
        self.inject_external_approval(
            ExternalApproval {
                id,
                session_id: self.session_id.clone(),
                provider: self.provider_kind(),
                options,
                headline: question.headline.clone(),
                reason: question.headline,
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
        let Some(Waiting { allows, undone, reply }) = self.own_asks.waiting.remove(approval_id) else { return true };
        let asked = std::time::Instant::now();
        self.external_approvals.resolve(approval_id);
        cx.emit(RuntimeEvent::ApprovalDecided(approval_id.to_owned()));
        if choice == "deny" {
            self.settle_own_card(approval_id, ApprovalState::Denied, cx);
            reply(Err(format!("the person said no to this: {undone}. Ask them before trying it again.")));
        } else {
            let for_session = choice == "session" && allows.is_some();
            if for_session {
                self.own_asks.allowed.extend(allows.clone());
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
        if choice == "session" && allows.is_some() {
            let same: Vec<String> = self.own_asks.waiting.iter().filter(|(_, other)| other.allows == allows).map(|(id, _)| id.clone()).collect();
            for id in same {
                self.decide_own(&id, "session", cx);
            }
        }
        true
    }

    /// The ask left without an answer (its turn ended, its task was
    /// stopped): the agent waiting on it hears that nothing was typed.
    pub(super) fn drop_own(&mut self, approval_id: &str) {
        if let Some(Waiting { undone, reply, .. }) = self.own_asks.waiting.remove(approval_id) {
            reply(Err(format!("the turn ended before the person answered: {undone}")));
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
