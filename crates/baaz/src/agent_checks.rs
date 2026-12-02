//! Commands Baaz runs itself to check work (docs/90 12.9): nobody's sandbox
//! or judge stands around them, so they are asked about like a command an
//! agent types into the terminal ([`crate::session::own_ask`]).
//!
//! * **One an agent supplies** (`check` on `delegate` and `session_watch`) is
//!   settled when it is supplied ([`Harness::agree_check`]), by the rules of
//!   a terminal command: refused when it installs into the person's own
//!   setup, asked about in Auto — a push by a push's card — and let through
//!   in the modes that settled it already. The task is made only after that,
//!   and its check never changes, so it runs again without asking.
//! * **One `.baaz/project.toml` declares** (F-163's rule,
//!   [`Declared::Check`]) is found where the work is, and an agent can write
//!   that file: the person sees it once per project, and again when it
//!   changes ([`Harness::project_check`]).
//! * **One the person names** in their own goal is theirs: no card.
//! * A check Baaz finds by convention (`npm test`, `cargo test`) is run as
//!   it is. What such a script does is the project's, as in the terminal.

use std::path::{Path, PathBuf};

use baaz_core::checks::Check;
use futures::channel::oneshot;
use gpui::{AppContext as _, Context, Task};

use crate::app::Harness;
use crate::project_run::Declared;
use crate::terminal::service::{AskKind, AskReply, Runs, TerminalAsk};

/// A [`TerminalAsk`]'s reply as an answer to wait for. The card settles at
/// once: the check runs later, and more than once.
fn reply_to(answered: oneshot::Sender<Result<(), String>>) -> AskReply {
    Box::new(move |answer| {
        let answer = answer.map(|done| {
            if let Some(done) = done {
                let _ = done.send(0);
            }
        });
        let _ = answered.send(answer);
    })
}

impl Harness {
    /// Whether the check `session`'s agent supplied may run, now and again
    /// for the work it is for; `Err` is what the agent hears.
    pub(crate) fn agree_check(&mut self, session: &str, root: &Path, check: Option<String>, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let Some(command) = check else { return Task::ready(Ok(())) };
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
            let kind = judged?;
            let (tx, rx) = oneshot::channel();
            let _ = this.update(cx, |this, cx| this.terminal_ask(TerminalAsk { session, kind, command, runs: Runs::Check, reply: reply_to(tx) }, cx));
            rx.await.unwrap_or_else(|_| Err("the session closed before the person answered: the check was not run".to_owned()))
        })
    }

    /// The check for work in `dir` that names none of its own, once the
    /// person has agreed to it where the project's file declares it; asked
    /// on a card in `session`. `Err`: why it may not run.
    pub(crate) fn project_check(&mut self, session: String, dir: PathBuf, cx: &mut Context<Self>) -> Task<Result<Check, String>> {
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let Some(command) = baaz_core::checks::declared(&dir) else { return Ok(baaz_core::checks::detect(&dir)) };
                    let project = baaz_core::worktrees::by_path(&crate::store::support_dir(), &dir).map_or(dir, |worktree| worktree.project_root);
                    if Declared::Check.agreed(&project).as_ref() == Some(&command) {
                        return Ok(Check::Command(command));
                    }
                    Err((project, command))
                })
                .await;
            let (project, command) = match found {
                Ok(check) => return Ok(check),
                Err(unseen) => unseen,
            };
            let no = format!("the person has not agreed to `{command}` from {}, which is new or has changed", baaz_core::worktrees::PROJECT_FILE);
            if provider::shell_guard::refuses_owner_config(&command) {
                return Err(no);
            }
            let (tx, rx) = oneshot::channel();
            let line = command.clone();
            let _ = this.update(cx, |this, cx| {
                if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &session, cx) {
                    runtime.update(cx, |rt, cx| rt.ask_declared_check(&line, reply_to(tx), cx));
                }
            });
            if !matches!(rx.await, Ok(Ok(()))) {
                return Err(no);
            }
            let agreed = command.clone();
            cx.background_spawn(async move { Declared::Check.agree(&project, &agreed) }).await?;
            Ok(Check::Command(command))
        })
    }
}
