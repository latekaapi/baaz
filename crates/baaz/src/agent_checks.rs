//! Commands Baaz runs itself to check work (docs/90 12.9): nobody's sandbox
//! or judge stands around them, so they are asked about like a command an
//! agent types into the terminal ([`crate::session::own_ask`]).
//!
//! * **One an agent supplies** (`check` on `delegate` and `session_watch`) is
//!   settled when it is supplied ([`Harness::agree_check`]), by the rules of
//!   a terminal command: refused when it installs into the person's own
//!   setup, asked about in Auto — a push by a push's card — and let through
//!   in the modes that settled it already. The task is made only after that
//!   (the call answers at once while a card is up, and its agent is told
//!   the rest: [`Asker`]), and its check never changes, so it runs again
//!   without asking.
//! * **One `.baaz/project.toml` declares** ('s rule,
//!   [`Declared::Check`]) is found where the work is, and an agent can write
//!   that file: the person sees it once per project, and again when it
//!   changes ([`Harness::project_check`]).
//! * **One the person names** in their own goal is theirs: no card.
//! * A check Baaz finds by convention (`npm test`, `cargo test`) is run as
//!   it is. What such a script does is the project's, as in the terminal.

use std::path::{Path, PathBuf};

use baaz_core::checks::Check;
use baaz_core::tasks::{Code, Refusal};
use futures::channel::oneshot;
use gpui::{AppContext as _, Context, Task};

use crate::app::Harness;
use crate::project_run::Declared;
use crate::terminal::service::{AskKind, AskReply, PaneCall, Runs, TerminalAsk};

/// A [`TerminalAsk`]'s reply as an answer to wait for.
fn reply_to(answered: oneshot::Sender<Result<(), String>>) -> AskReply {
    Box::new(move |answer| drop(answered.send(answer)))
}

/// One ask waiting on a declared command's card ([`Harness::ask_declared`]).
pub(crate) type DeclaredReply = oneshot::Sender<Result<(), Option<String>>>;

/// What the agent hears when nobody was left to ask.
const CLOSED: &str = "the session closed before the person answered: the check was not run";

/// Whether a check an agent supplied may run ([`Harness::agree_check`]).
pub(crate) enum Agreed {
    /// Settled; `Err` is what the agent hears.
    Settled(Result<(), String>),
    /// The person is asked: what they must do, and their answer to come.
    Asked { step: String, answer: oneshot::Receiver<Result<(), String>> },
}

/// The agent an orchestration call answers: the call itself, or, once it
/// was answered `waiting_for_you`, its session, told when the work is done
/// (plan 101 F3).
pub(crate) enum Asker {
    Call(PaneCall),
    Told(PaneCall),
}

impl Asker {
    pub(crate) fn call(&self) -> &PaneCall {
        match self {
            Asker::Call(call) | Asker::Told(call) => call,
        }
    }

    /// Settle the check `call` supplied, then answer to come: `None` when
    /// it may not run, and the agent has heard why. A card answers `call`
    /// at once with the person's step.
    pub(crate) async fn agreed(call: PaneCall, agreed: Task<Agreed>, this: &gpui::WeakEntity<Harness>, cx: &mut gpui::AsyncApp) -> Option<Self> {
        let (asker, answer) = match agreed.await {
            Agreed::Settled(answer) => (Asker::Call(call), answer),
            Agreed::Asked { step, answer } => {
                call.answer(Ok(serde_json::json!({"status": "waiting_for_you", "waiting_for_you": step, "note": "No task was made yet. End your turn: Baaz goes on once the person answers on the card, and tells you what happened. Do not call this again meanwhile."})));
                (Asker::Told(call), answer.await.unwrap_or_else(|_| Err(CLOSED.to_owned())))
            }
        };
        match answer {
            Ok(()) => Some(asker),
            Err(why) => {
                asker.answer(Err(crate::orchestra::refuse(Refusal::new(Code::WrongState, why))), this, cx);
                None
            }
        }
    }

    pub(crate) fn answer(self, outcome: Result<serde_json::Value, String>, this: &gpui::WeakEntity<Harness>, cx: &mut gpui::AsyncApp) {
        match self {
            Asker::Call(call) => call.answer(outcome),
            told => drop(this.update(cx, |this, cx| told.answer_in(outcome, this, cx))),
        }
    }

    pub(crate) fn answer_in(self, outcome: Result<serde_json::Value, String>, this: &mut Harness, cx: &mut Context<Harness>) {
        match self {
            Asker::Call(call) => call.answer(outcome),
            Asker::Told(call) => {
                let body = outcome.map_or_else(|refusal| refusal, |result| result.to_string());
                this.tell_lead(&call.session, format!("The {} that waited for the person has its answer:\n{body}", call.tool), cx);
            }
        }
    }
}

impl Harness {
    /// Say `words` to the lead `session`, after its turn when it has one.
    pub(crate) fn tell_lead(&mut self, session: &str, words: String, cx: &mut Context<Self>) {
        match self.registry.find_runtime(self.active.as_ref(), session, cx) {
            Some(runtime) => runtime.update(cx, |rt, cx| rt.send_or_queue(baaz_core::origin::from_baaz(&words), cx)),
            None => crate::baaz_log!("orchestra: {session} is closed, so it was not told: {words}"),
        }
    }

    /// Whether the check `session`'s agent supplied may run, now and again
    /// for the work it is for: settled at once, or a card is up
    /// ([`Agreed::Asked`]) and the call that supplied it is answered before
    /// the person is (plan 101 F3).
    pub(crate) fn agree_check(&mut self, session: &str, root: &Path, check: Option<String>, cx: &mut Context<Self>) -> Task<Agreed> {
        let Some(command) = check else { return Task::ready(Agreed::Settled(Ok(()))) };
        let (session, root) = (session.to_owned(), root.to_owned());
        cx.spawn(async move |this, cx| {
            let line = command.clone();
            let judged = cx
                .background_spawn(async move {
                    if provider::shell_guard::refuses_owner_config(&line) {
                        return Err(provider::shell_guard::OWNER_CONFIG_REFUSAL.to_owned());
                    }
                    Ok(provider::shell_guard::push_in(&line, &|name| provider::shell_guard::git_alias(&root, name)).map_or(AskKind::Command, AskKind::Push))
                })
                .await;
            let kind = match judged {
                Ok(kind) => kind,
                Err(why) => return Agreed::Settled(Err(why)),
            };
            let (tx, mut rx) = oneshot::channel();
            let step = format!("agree to the check `{}` on the card in your session", command.trim());
            let _ = this.update(cx, |this, cx| this.terminal_ask(TerminalAsk { session, kind, command, runs: Runs::Check, reply: reply_to(tx) }, cx));
            // Answered already: the session's mode or an earlier yes settled it.
            match rx.try_recv() {
                Ok(Some(answer)) => Agreed::Settled(answer),
                Ok(None) => Agreed::Asked { step, answer: rx },
                Err(_) => Agreed::Settled(Err(CLOSED.to_owned())),
            }
        })
    }

    /// The check for work in `dir` that names none of its own, once the
    /// person has agreed to it where the project's file declares it; asked
    /// on a card in `session`. `Err`: why it may not run.
    pub(crate) fn project_check(&mut self, session: String, dir: PathBuf, cx: &mut Context<Self>) -> Task<Result<Check, String>> {
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { found_check(&dir) }).await;
            let (project, command) = match found {
                Ok(check) => return Ok(check),
                Err(unseen) => unseen,
            };
            if provider::shell_guard::refuses_owner_config(&command) {
                return Err(provider::shell_guard::OWNER_CONFIG_REFUSAL.to_owned());
            }
            let no = not_agreed(&command);
            let asked = this.update(cx, |this, cx| this.ask_declared(session, Declared::Check, project, command.clone(), cx)).map_err(|_| no.clone())?;
            match asked.await {
                Ok(()) => Ok(Check::Command(command)),
                Err(_) => Err(no),
            }
        })
    }

    /// Ask the person, on a card in `session`, to agree to `command`, which
    /// `project`'s file declares, and record the yes. `Err(None)`: they did
    /// not agree; `Err(Some(why))`: the yes could not be recorded.
    ///
    /// Plan 101 F3: one card per command. Every ask waits on its own
    /// receiver in the card's list; the first puts the card up, and a task
    /// of its own (not the asker's, which its caller may drop) takes the
    /// answer, records an agreement and answers every ask, so the list
    /// always clears.
    pub(crate) fn ask_declared(&mut self, session: String, kind: Declared, project: PathBuf, command: String, cx: &mut Context<Self>) -> Task<Result<(), Option<String>>> {
        let key = (session.clone(), kind, command.clone());
        let (tx, rx) = oneshot::channel();
        let asks = &mut self.registry.orchestra.check_asks;
        let first = !asks.contains_key(&key);
        asks.entry(key.clone()).or_default().push(tx);
        if first {
            let (card, answered) = oneshot::channel();
            match self.registry.find_runtime(self.active.as_ref(), &session, cx) {
                Some(runtime) => runtime.update(cx, |rt, cx| match kind {
                    Declared::Setup => rt.ask_declared_setup(&command, reply_to(card), cx),
                    Declared::Check => rt.ask_declared_check(&command, reply_to(card), cx),
                    Declared::Run => rt.ask_declared_run(&command, reply_to(card), cx),
                }),
                None => drop(card),
            }
            cx.spawn(async move |this, cx| {
                let answer = match answered.await {
                    Ok(Ok(())) => cx.background_spawn(async move { kind.agree(&project, &command) }).await.map_err(Some),
                    _ => Err(None),
                };
                let _ = this.update(cx, |this, _| {
                    for tx in this.registry.orchestra.check_asks.remove(&key).unwrap_or_default() {
                        let _ = tx.send(answer.clone());
                    }
                });
            })
            .detach();
        }
        cx.spawn(async move |_, _| rx.await.unwrap_or(Err(None)))
    }

    /// Plan 101 F3: whether `dir`'s project check waits for the person (a
    /// command its file declares that they have not agreed to): that
    /// command. Blocking.
    pub(crate) fn project_check_waits(dir: &Path) -> Option<String> {
        // One that is refused outright is never asked about.
        found_check(dir).err().map(|(_, command)| command).filter(|command| !provider::shell_guard::refuses_owner_config(command))
    }
}

/// The check for work in `dir` when nobody is to be asked: `Err` says it
/// waits for the person's yes. Blocking.
pub(crate) fn project_check_agreed(dir: &Path) -> Result<Check, String> {
    found_check(dir).map_err(|(_, command)| not_agreed(&command))
}

fn not_agreed(command: &str) -> String {
    format!("the person has not agreed to `{command}` from {}, which is new or has changed", baaz_core::worktrees::PROJECT_FILE)
}

/// The check for work in `dir`: the one its project's file declares once
/// the person agreed to it, else the one Baaz finds; `Err` with the project
/// and the command when the person has not agreed to it. Blocking.
fn found_check(dir: &Path) -> Result<Check, (PathBuf, String)> {
    let Some(command) = baaz_core::checks::declared(dir) else { return Ok(baaz_core::checks::detect(dir)) };
    let project = baaz_core::worktrees::by_path(&crate::store::support_dir(), dir).map_or(dir.to_path_buf(), |worktree| worktree.project_root);
    if Declared::Check.agreed(&project).as_ref() == Some(&command) {
        return Ok(Check::Command(command));
    }
    Err((project, command))
}

