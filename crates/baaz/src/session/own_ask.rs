//! Baaz's own approval for what an agent sends through Baaz's terminal
//! tools, and to other sessions (12.3,
//! [`SessionRuntime::ask_message`]), and for the commands Baaz runs to
//! check work (12.9: [`crate::agent_checks`]).
//!
//! The dock's shell is the person's own: no provider's sandbox, judge or
//! approval covers what `terminal_run` and `terminal_send` type there. In
//! Auto, a command puts up the same card a provider's ask draws, in the
//! session that asked: Once, This session or Deny. "This session" answers
//! the session's later commands — and its workers' — but never a push to a
//! remote ([`provider::shell_guard::push_in`]), which has a card and a "This
//! session" of its own; one that replaces or deletes there asks every time
//! (12.2). In Ask the provider asks for the tool call itself;
//! a push no such card was answered for has Baaz's. Full access asks
//! nothing, and Read-only refuses the tool.

use std::collections::{HashMap, HashSet};

use aui_protocol::{ApprovalBodyKind, ApprovalState, Block, Delta, PermissionMode};

use super::*;
use crate::providers::ExternalApproval;
use crate::terminal::service::{AskKind, AskReply, Runs};
use provider::shell_guard::Push;

/// The prefix of a Baaz card's approval id: what tells its answer from one
/// a provider waits on.
pub(crate) const OWN_PREFIX: &str = "baaz-ask-";

/// The tool of Baaz's own card for the first use of another app.
pub(crate) const DESKTOP_APP: &str = "desktop_app";
/// The tool of Baaz's own card for a control in another app that sends,
/// pays, deletes, uploads or signs in.
pub(crate) const DESKTOP_PRESS: &str = "desktop_press";
/// The tool of Baaz's own card for bringing another app to the front.
pub(crate) const DESKTOP_FRONT: &str = "desktop_front";
/// The tool of Baaz's own card for starting an app from outside the
/// project.
pub(crate) const DESKTOP_LAUNCH: &str = "desktop_launch_outside";

/// A desktop card's question and what it lets the agent do, by its tool.
pub(crate) fn desktop_card(tool: &str) -> Option<(&'static str, &'static str)> {
    Some(match tool {
        DESKTOP_APP => ("Use this app", "use another app on this Mac"),
        DESKTOP_PRESS => ("Press this", "press something in another app"),
        DESKTOP_FRONT => ("Bring this app to the front", "bring another app to the front"),
        DESKTOP_LAUNCH => ("Start this app", "start an app from outside the project"),
        _ => return None,
    })
}

impl AskKind {
    /// What the card says of `command`.
    fn question(self, command: &str, runs: Runs) -> Question {
        match (self, &runs) {
            (AskKind::DesktopApp(tier), Runs::App { name, bundle_id }) => return Question::desktop_app(name, bundle_id, tier),
            (AskKind::DesktopPress, Runs::App { name, .. }) => return Question::desktop_press(name, command),
            (AskKind::DesktopFront, Runs::App { name, bundle_id }) => return Question::desktop_front(name, bundle_id),
            (AskKind::DesktopLaunch, Runs::App { name, .. }) => return Question::desktop_launch(name, command, false),
            (AskKind::DesktopLaunchInProject, Runs::App { name, .. }) => return Question::desktop_launch(name, command, true),
            _ => {}
        }
        let (reason, headline, allows) = match self {
            AskKind::Command => ("Baaz's terminal is your own shell: this runs with your access to this Mac.", "Run a command in the terminal?", Some(Allowed::Command)),
            AskKind::Push(Push::Plain) => (Push::Plain.reason(), "Send work to a remote?", Some(Allowed::Push)),
            AskKind::Push(Push::Force) => (Push::Force.reason(), "Replace or delete work on a remote?", None),
            AskKind::DesktopApp(_) | AskKind::DesktopPress | AskKind::DesktopFront | AskKind::DesktopLaunch | AskKind::DesktopLaunchInProject => unreachable!("an app is asked about with its app"),
        };
        if runs == Runs::Check {
            // One yes covers the check for as long as its work runs.
            let (reason, headline) = match self {
                AskKind::Command => ("Baaz runs this itself to check the agent's work, with your access to this Mac.", "Run a command to check the work?"),
                AskKind::Push(Push::Plain) => ("This check sends work to a remote, each time Baaz runs it for this work.", headline),
                AskKind::Push(Push::Force) => ("This check replaces or deletes work on a remote, each time Baaz runs it for this work.", headline),
                AskKind::DesktopApp(_) | AskKind::DesktopPress | AskKind::DesktopFront | AskKind::DesktopLaunch | AskKind::DesktopLaunchInProject => unreachable!("a check runs no app"),
            };
            return Question::check(command, reason, headline, allows, "the check was not run and no task was made");
        }
        let (target, send) = match &runs {
            Runs::Keys { target, .. } => (target.clone(), true),
            _ => (command.trim().to_owned(), false),
        };
        let mut question = Question {
            terminal: Some(TerminalCard { target, send, keys_title: None }),
            tool: "terminal_run",
            body: ApprovalBodyKind::Command,
            line: command.trim().to_owned(),
            reason: reason.to_owned(),
            headline: headline.to_owned(),
            allows,
            undone: "nothing was typed",
        };
        if let (AskKind::Command, Runs::Keys { program: Some(program), preview, .. }) = (self, runs) {
            question.tool = "terminal_send";
            question.line = preview;
            question.reason = "The program is already running in your terminal with your access to this Mac.".to_owned();
            question.headline = format!("Send keys to {program}?");
            if let Some(card) = &mut question.terminal {
                card.keys_title = Some(question.headline.clone());
            }
        }
        question
    }
}

/// What "This session" on a card answers from then on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Allowed {
    /// Terminal commands that are no push.
    Command,
    /// Pushes that only add.
    Push,
    /// Messages to session `to`, while it has `mode`; `away` says it is
    /// another project's, which a yes for one of this project never covers.
    Message { to: String, mode: PermissionMode, away: bool },
    /// This command, as a project's declared check: agreed to with Always here, for
    /// the project remembers it ([`crate::project_run::Declared::Check`]).
    ProjectCheck(String),
    /// The app with this bundle id, through the desktop tools, as far as its
    /// tier allows. Gone with the runtime: a relaunch asks again.
    DesktopApp(String),
    /// Bringing the app with this bundle id to the front.
    DesktopFront(String),
    /// Starting the app at this path, outside the project.
    DesktopLaunch(String),
}

impl Allowed {
    /// Whether one yes stands for the rest, with no "This session" to press.
    fn by_one_yes(&self) -> bool {
        matches!(self, Allowed::ProjectCheck(_))
    }
}

/// One card of Baaz's own.
pub(crate) struct Question {
    terminal: Option<TerminalCard>,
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

impl Question {
    /// The first use of another app on this Mac in a session.
    fn desktop_app(name: &str, bundle_id: &str, tier: desktop_core::safety::Tier) -> Self {
        use desktop_core::safety::Tier;
        let reason = match tier {
            Tier::Full => "It can read this app's windows and click, type and choose menu items in them, with your access to this Mac.",
            Tier::Click => "It can read this app's windows, and click and scroll in them; it cannot type there.",
            Tier::Read | Tier::Refused => "It can read this app's windows and take pictures of them; it cannot act there.",
        };
        Self {
            terminal: None,
            tool: DESKTOP_APP,
            body: ApprovalBodyKind::Other,
            line: name.to_owned(),
            reason: reason.to_owned(),
            headline: format!("Let the agent use {name}?"),
            allows: Some(Allowed::DesktopApp(bundle_id.to_owned())),
            undone: "nothing was read or done in that app",
        }
    }

    /// A control in another app that sends, pays, deletes, uploads or
    /// signs in: asked every time, with no "This session".
    fn desktop_press(app: &str, title: &str) -> Self {
        Self {
            terminal: None,
            tool: DESKTOP_PRESS,
            body: ApprovalBodyKind::Other,
            line: format!("“{}” in {app}", title.trim()),
            reason: "Baaz asks every time an agent presses something that sends, pays, deletes, uploads or signs in.".to_owned(),
            headline: format!("Let the agent press “{}” in {app}?", title.trim()),
            allows: None,
            undone: "nothing was pressed or done in that app",
        }
    }

    /// A step that lands only with the app in front, over what the person
    /// is doing; "This session" covers that app.
    fn desktop_front(app: &str, bundle_id: &str) -> Self {
        Self {
            terminal: None,
            tool: DESKTOP_FRONT,
            body: ApprovalBodyKind::Other,
            line: app.to_owned(),
            reason: format!("{app} does not take this step in the background. Bringing it to the front moves it over what you are doing."),
            headline: format!("Let the agent bring {app} to the front?"),
            allows: Some(Allowed::DesktopFront(bundle_id.to_owned())),
            undone: "the app stayed where it was and the step was not done",
        }
    }

    /// Starting an app: it runs with the person's access, like any app
    /// they open. `line` is its path and arguments, as shown; "This
    /// session" covers that path with those arguments only.
    fn desktop_launch(app: &str, line: &str, inside: bool) -> Self {
        let whose = if inside { "is built in this project" } else { "is not built in this project" };
        Self {
            terminal: None,
            tool: DESKTOP_LAUNCH,
            body: ApprovalBodyKind::Other,
            line: line.to_owned(),
            reason: format!("{app} {whose}. It starts in the background, with the arguments shown, and runs with your access to this Mac."),
            headline: format!("Let the agent start {app}?"),
            allows: Some(Allowed::DesktopLaunch(line.to_owned())),
            undone: "nothing was started",
        }
    }

    /// One about a command Baaz itself would run.
    fn check(command: &str, reason: &str, headline: &str, allows: Option<Allowed>, undone: &'static str) -> Self {
        Self { terminal: None, tool: "check", body: ApprovalBodyKind::Command, line: command.trim().to_owned(), reason: reason.to_owned(), headline: headline.to_owned(), allows, undone }
    }
}

/// A session's own cards waiting on the person, and what the person allowed
/// for the rest of it. per session, held by its runtime only, under
/// the lane's current id; gone with the runtime, never copied to a fork or a
/// hand-off, so a reopened session asks again. A worker's ask reads its
/// lead's [`Asks::allows_terminal`](super::runtime_parts::Asks::allows_terminal); nothing is copied to it. An
/// [`Allowed::Message`] names its receiver; one that is gone is never asked
/// about.
#[derive(Default)]
pub(crate) struct OwnAsks {
    allowed: HashSet<Allowed>,
    /// Terminal commands the person said yes to on the provider's own card
    /// for the call, not run yet: the same command is not asked again.
    said_yes: Vec<String>,
    waiting: HashMap<String, Waiting>,
}

impl OwnAsks {
    pub(super) fn terminal_asks(&self) -> TerminalAsks {
        TerminalAsks(self.waiting.iter().filter_map(|(id, waiting)| Some((id.clone(), waiting.terminal.clone()?))).collect())
    }

    /// A yes to one command does not outlive the turn it was given in.
    pub(super) fn turn_over(&mut self) {
        self.said_yes.clear();
    }
}

/// The bridge holds the command in a separate turn from its live tool
/// row. Share only the pending terminal cards with the transcript.
#[derive(Default)]
pub(crate) struct TerminalAsks(HashMap<String, Rc<TerminalCard>>);

struct TerminalCard {
    target: String,
    send: bool,
    keys_title: Option<String>,
}

impl TerminalAsks {
    pub(crate) fn title(&self, id: &str) -> Option<String> {
        self.0.get(id)?.keys_title.clone()
    }

    pub(crate) fn waiting(&self, call: &aui_protocol::ToolCall) -> bool {
        use aui_protocol::ToolStatus;
        use mcp_bridge::names;
        if call.status == ToolStatus::Pending {
            return crate::tool_words::terminal_input(call).is_some();
        }
        if call.status != ToolStatus::Running || self.0.is_empty() {
            return false;
        }
        let Some((tool, target)) = crate::tool_words::terminal_input(call) else { return false };
        self.0.values().any(|card| card.send == (tool == names::TERMINAL_SEND) && card.target == target.trim())
    }
}

struct Waiting {
    terminal: Option<Rc<TerminalCard>>,
    allows: Option<Allowed>,
    undone: &'static str,
    reply: AskReply,
}

impl SessionRuntime {
    /// The mode, as a provider's notification would set it.
    #[cfg(test)]
    pub(crate) fn set_mode_for_test(&mut self, mode: PermissionMode) {
        self.store.set_mode(mode);
    }

    /// The person answered the provider's own card `approval_id`. A yes to a
    /// `terminal_run` is a yes to that command, so Baaz does not put the same
    /// question after it; "This session" there says what it says here.
    pub(super) fn note_terminal_answer(&mut self, approval_id: &str, choice_id: &str) {
        let Some(session) = self.store.session() else { return };
        let mut blocks = session.turns.iter().rev().flat_map(|turn| turn.blocks());
        let Some((tool, command, choices)) = blocks.find_map(|block| match block {
            Block::Approval { id, tool, command, choices, .. } if id == approval_id => Some((tool, command, choices)),
            _ => None,
        }) else { return };
        if !matches!(transcript_core::approval::mcp_name(tool), ("baaz" | "", "terminal_run")) {
            return;
        }
        let Some(choice) = choices.iter().find(|choice| {
            use aui_protocol::ApprovalDecision::{Always, ApprovedForSession, Once, PolicyAmendment};
            choice.id == choice_id && matches!(choice.decision, Once | Always | ApprovedForSession | PolicyAmendment)
        }) else { return };
        let stands = choice.scope != aui_protocol::ApprovalScope::ThisCommand;
        self.asks.own_asks.said_yes.push(command.trim().to_owned());
        if stands {
            self.asks.own_asks.allowed.insert(Allowed::Command);
        }
    }

    /// An agent's terminal command: run it, or ask first.
    /// `lead_allows`: the person allowed its lead's terminal commands, which
    /// covers a worker's.
    pub(crate) fn ask_terminal(&mut self, kind: AskKind, command: &str, runs: Runs, lead_allows: bool, reply: AskReply, cx: &mut Context<Self>) {
        // A provider with no modes of its own (ACP) asks for every act tool.
        let has_modes = crate::providers::capability_state(self.provider_kind(), provider::Capability::SessionConfig).allows_attempt();
        // In Ask the provider has asked for the call itself, unless a yes the
        // person gave it earlier stands for the whole tool: a command goes
        // through on that, a push never does.
        // Another app is asked about in every mode and on every provider:
        // no provider's card covers it.
        // An app of the project starts like a command the session's mode
        // runs without asking (full access); otherwise it is asked about.
        if kind == AskKind::DesktopLaunchInProject && has_modes && matches!(self.mode(), PermissionMode::AllowAll) {
            return reply(Ok(()));
        }
        if matches!(kind, AskKind::DesktopApp(_) | AskKind::DesktopPress | AskKind::DesktopFront | AskKind::DesktopLaunch | AskKind::DesktopLaunchInProject) {
            return self.ask_person(kind.question(command, runs), reply, cx);
        }
        let asks = match self.mode() {
            PermissionMode::OnRequest => kind != AskKind::Command || !lead_allows,
            PermissionMode::PromptUnmatched => kind != AskKind::Command,
            PermissionMode::AllowAll | PermissionMode::DenyUnmatched => false,
        };
        if !asks || !has_modes {
            return reply(Ok(()));
        }
        if let Some(at) = self.asks.own_asks.said_yes.iter().position(|said| said == command.trim()) {
            self.asks.own_asks.said_yes.swap_remove(at);
            return reply(Ok(()));
        }
        self.ask_person(kind.question(command, runs), reply, cx);
    }

    /// docs/90 12.9: the check `.baaz/project.toml` declares, new or changed
    /// since the person agreed to one, whatever the session's mode.
    pub(crate) fn ask_declared_check(&mut self, command: &str, reply: AskReply, cx: &mut Context<Self>) {
        let reason = format!("This is the check {} asks for. Baaz asks once, and again if it changes.", baaz_core::worktrees::PROJECT_FILE);
        self.ask_person(Question::check(command, &reason, "Run this project's check?", Some(Allowed::ProjectCheck(command.to_owned())), "the check was not run"), reply, cx);
    }

    /// Plan 100 §8: the `setup` `.baaz/project.toml` declares, new or
    /// changed since the person agreed to one, before a worker opens in a
    /// worktree that needs it; asked on the lead's card, whatever its mode.
    pub(crate) fn ask_declared_setup(&mut self, command: &str, reply: AskReply, cx: &mut Context<Self>) {
        let reason = format!(
            "{} runs this in every new worktree. The worker starts once it has run. Baaz asks once, and again if it changes.",
            baaz_core::worktrees::PROJECT_FILE
        );
        self.ask_person(Question::check(command, &reason, "Run this project's setup?", None, "the setup was not run, and the worker starts without it"), reply, cx);
    }

    /// Ask once, by the `run` a project's file declares, whether Baaz may
    /// start it to capture its screens (plan 101 V4). The person's own Run
    /// remembers the same yes.
    pub(crate) fn ask_declared_run(&mut self, command: &str, reply: AskReply, cx: &mut Context<Self>) {
        let reason = format!(
            "{} names this as the project's app. Baaz starts a copy of it on ports of its own, captures the screens the work changes, and stops it. Baaz asks once, and again if it changes.",
            baaz_core::worktrees::PROJECT_FILE
        );
        self.ask_person(Question::check(command, &reason, "Run this project's app?", None, "the screens were not captured"), reply, cx);
    }

    /// Work that came back without passing (or that Baaz stopped), to be
    /// landed all the same; `headline` says which. Asked every time.
    pub(crate) fn ask_unproven(&mut self, title: &str, headline: String, why: String, reply: AskReply, cx: &mut Context<Self>) {
        let question = Question {
            terminal: None,
            tool: crate::transcript::UNPROVEN_LAND,
            body: ApprovalBodyKind::Other,
            line: title.to_owned(),
            reason: why,
            headline,
            allows: None,
            undone: "nothing was landed",
        };
        self.ask_person(question, reply, cx);
    }

    /// docs/90 12.3: an agent's message to the session shown as `title`
    /// that the person decides about, and `why`; `allows` is what "This
    /// session" answers after it ([`Allowed::Message`]).
    pub(crate) fn ask_message(&mut self, allows: Allowed, title: &str, why: String, words: &str, reply: AskReply, cx: &mut Context<Self>) {
        let question = Question {
            terminal: None,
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
        if question.allows.as_ref().is_some_and(|allows| self.asks.own_asks.allowed.contains(allows)) {
            return reply(Ok(()));
        }
        let id = format!("{OWN_PREFIX}{}", provider::new_request_id());
        // Plan 101 F3: no turn waits on a command Baaz itself runs, or on a
        // land: the lead is told to end its turn, and the card stays up.
        let outlives_turn = matches!(question.tool, "check" | crate::transcript::UNPROVEN_LAND);
        let mut deny = provider::ApprovalAnswer::Deny.choice("deny");
        deny.accepts_feedback = false;
        // A yes that is kept says so ("Always here"), never "Once".
        let kept = question.allows.as_ref().is_some_and(Allowed::by_one_yes);
        let yes = if kept { provider::ApprovalAnswer::AlwaysHere } else { provider::ApprovalAnswer::Once };
        let mut choices = vec![yes.choice("once"), deny];
        // A check runs as often as its work needs, on one yes.
        if question.tool == "check" && !kept {
            choices[0].label = "Allow".to_owned();
        }
        if question.allows.is_some() && !kept {
            choices.insert(1, provider::ApprovalAnswer::ThisSession.choice("session"));
        }
        let options = provider::ApprovalOption::of_choices(&choices);
        let terminal = question.terminal.map(Rc::new);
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
            changes: Vec::new(),
        };
        crate::baaz_log!("provider approval {id}: Baaz asks the person ({}; a turn {})", question.tool, if self.turn.busy() { "runs" } else { "does not run" });
        let landed = self.append_client_block(&id, card);
        self.announce_landed(&landed, cx);
        self.asks.own_asks.waiting.insert(id.clone(), Waiting { terminal, allows: question.allows, undone: question.undone, reply });
        self.inject_external_approval(
            ExternalApproval {
                id: id.clone(),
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
        if outlives_turn {
            self.asks.external_approvals.note_outlives_turn(&id);
        }
    }

    /// The person answered one of Baaz's own cards; `false` when `approval_id` is
    /// not one, so the answer is the provider's.
    pub(super) fn decide_own(&mut self, approval_id: &str, choice: &str, cx: &mut Context<Self>) -> bool {
        if !approval_id.starts_with(OWN_PREFIX) {
            return false;
        }
        // A second press finds nothing waiting and changes nothing.
        let Some(Waiting { allows, undone, reply, .. }) = self.asks.own_asks.waiting.remove(approval_id) else { return true };
        self.asks.external_approvals.resolve(approval_id);
        cx.emit(RuntimeEvent::ApprovalDecided(approval_id.to_owned()));
        self.remove_own_card(approval_id, cx);
        if choice == "deny" {
            reply(Err(format!("{}{undone}. Ask them before trying it again.", transcript_core::PERSON_SAID_NO)));
        } else {
            let stands = (choice == "session" && allows.is_some()) || allows.as_ref().is_some_and(Allowed::by_one_yes);
            if stands {
                self.asks.own_asks.allowed.extend(allows.clone());
            }
            reply(Ok(()));
        }
        cx.emit(super::SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
        // "This session" answers the same question already waiting beside it.
        if allows.as_ref().is_some_and(|allows| choice == "session" || (allows.by_one_yes() && choice != "deny")) {
            let same: Vec<String> = self.asks.own_asks.waiting.iter().filter(|(_, other)| other.allows == allows).map(|(id, _)| id.clone()).collect();
            for id in same {
                self.decide_own(&id, choice, cx);
            }
        }
        true
    }

    /// Take an answered card down. It is a turn of its own, after the one
    /// that asked, so what it settled to stood under that turn's final answer; the agent's own tool row says what ran, or that it was refused.
    fn remove_own_card(&mut self, id: &str, cx: &mut Context<Self>) {
        let landed = self.store.apply_deltas(vec![Delta::TurnRemoved { turn_id: id.to_owned() }]);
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
        let leads = std::iter::successors(self.terminal_service.page_tools.worker_lead(&ask.session), |lead| self.terminal_service.page_tools.worker_lead(lead));
        let lead_allows = leads.take(baaz_core::tasks::MAX_DEPTH as usize).any(|lead| runtime(&lead, cx).is_some_and(|rt| rt.read(cx).asks.allows_terminal()));
        caller.update(cx, |rt, cx| rt.ask_terminal(ask.kind, &ask.command, ask.runs, lead_allows, ask.reply, cx));
    }
}

impl super::runtime_parts::Asks {
    /// Whether the person allowed this session's terminal commands.
    pub(crate) fn allows_terminal(&self) -> bool {
        self.own_asks.allowed.contains(&Allowed::Command)
    }

    /// The provider's child is gone: its cards go, and so do Baaz's own
    /// that a call of its turn waited on; the ones no turn waits on stay.
    pub(super) fn drop_own_of_child(&mut self) {
        self.external_approvals.clear_except(|id| id.starts_with(OWN_PREFIX));
        let gone: Vec<String> = self.own_asks.waiting.keys().filter(|id| self.external_approvals.arrival(id).is_none()).cloned().collect();
        for id in gone {
            self.drop_own(&id);
        }
    }

    /// The ask left without an answer (its turn ended, its task was
    /// stopped): the agent waiting on it hears that nothing was typed.
    pub(super) fn drop_own(&mut self, approval_id: &str) {
        if let Some(Waiting { undone, reply, .. }) = self.own_asks.waiting.remove(approval_id) {
            reply(Err(format!("the turn ended before the person answered: {undone}")));
        }
    }
}
