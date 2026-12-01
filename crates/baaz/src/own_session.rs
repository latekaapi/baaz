//! The session's own commands for its agent, the app half (docs/90 6.4,
//! F-047, F-078): `session_rename`, `session_compact`, `session_archive`
//! and `session_continue_in` arrive from the terminal service as a
//! [`PaneCall`] and run the paths the person's `/name`, `/compact`,
//! `/archive` and `/continue` run — never a second implementation.
//!
//! * The caller is the bridge's session (rule 20). A call acts on it, or on
//!   a session it opened (`session_new`, `delegate`: the sidebar's
//!   `worker_leads`); any other session is refused.
//! * The caller asks from inside its own running turn, so a compact, an
//!   archive or the Continue in… confirm on a session whose turn runs waits
//!   for that turn to end (polled, the way the row menu's follow-up waits
//!   for a session to open); an idle session acts at once.
//! * Every path that does nothing answers an error (rule 37).

use baaz_core::tasks::{Code, Refusal};
use gpui::Context;
use serde_json::{json, Value};

use crate::app::Harness;
use crate::providers::ProviderId;
use crate::terminal::service::PaneCall;

/// The tools the harness answers, in the bridge's contract order.
pub const OWN_SESSION_TOOL_NAMES: [&str; 4] = ["session_rename", "session_compact", "session_archive", "session_continue_in"];

/// How often a deferred command looks whether its session's turn ended.
const AFTER_TURN_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// How long a deferred command waits for the turn at most (four hours):
/// past it, nothing is done and the log says so.
const AFTER_TURN_TICKS: u32 = 4 * 60 * 60 * 4;

/// What waits for the turn to end.
#[derive(Clone, Debug)]
enum Deferred {
    Compact { focus: Option<String> },
    Archive,
    ContinueIn { to: ProviderId },
}

fn refuse(code: Code, message: impl Into<String>) -> String {
    let refusal = Refusal::new(code, message);
    let code = serde_json::to_value(refusal.code).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    format!("[{code}] {}", refusal.message)
}

fn text(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

impl Harness {
    /// The service's hook for one of the session's own tools.
    pub(crate) fn own_session_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let target = match self.own_session_target(&call, cx) {
            Ok(target) => target,
            Err(why) => return call.answer(Err(why)),
        };
        let outcome = match call.tool.as_str() {
            "session_rename" => self.agent_rename(&target, &call.params, cx),
            "session_compact" => {
                let focus = text(&call.params, "focus");
                self.agent_compact(&target, focus, cx)
            }
            "session_archive" => self.agent_defer(&target, Deferred::Archive, cx),
            "session_continue_in" => self.agent_continue_in(&target, &call.params, cx),
            other => Err(refuse(Code::NotFound, format!("{other} is not one of the session's own tools"))),
        };
        call.answer(outcome);
    }

    /// The session a call acts on: `session` when the caller opened it,
    /// else the caller's own. Either must be a row Baaz lists.
    fn own_session_target(&self, call: &PaneCall, cx: &gpui::App) -> Result<String, String> {
        let list = self.session_list.read(cx);
        let target = match text(&call.params, "session").or_else(|| text(&call.params, "sessionId")) {
            Some(named) if named != call.session => {
                if list.worker_leads.get(&named).map(String::as_str) != Some(call.session.as_str()) {
                    return Err(refuse(Code::NotYours, format!("`{named}` is not this session or one it opened; only the person changes other sessions")));
                }
                named
            }
            _ => call.session.clone(),
        };
        if !list.sessions.iter().any(|entry| entry.id == target) {
            return Err(refuse(Code::NotFound, format!("`{target}` is not a session Baaz lists")));
        }
        Ok(target)
    }

    /// The name the sidebar shows for `id`.
    fn shown_name(&self, id: &str, cx: &gpui::App) -> String {
        let list = self.session_list.read(cx);
        list.overrides
            .get(id)
            .and_then(|meta| meta.name.clone())
            .or_else(|| list.sessions.iter().find(|entry| entry.id == id).map(|entry| entry.label.clone()))
            .unwrap_or_else(|| id.to_owned())
    }

    /// `session_rename`: the override `/name` writes.
    fn agent_rename(&mut self, target: &str, params: &Value, cx: &mut Context<Self>) -> Result<Value, String> {
        let Some(name) = text(params, "name") else {
            return Err(refuse(Code::BadArgument, "give the new name"));
        };
        self.set_override(target, |meta| meta.name = Some(name.clone()), cx);
        crate::baaz_log!("own session: {target} renamed by its agent");
        Ok(json!({"session": target, "name": name, "state": "renamed; the sidebar shows the new name"}))
    }

    /// `session_compact`: refused where the provider cannot compact (the
    /// banner `/compact` would show), else `/compact`'s path, now or when
    /// the turn ends.
    fn agent_compact(&mut self, target: &str, focus: Option<String>, cx: &mut Context<Self>) -> Result<Value, String> {
        let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), target, cx) else {
            return Err(refuse(Code::NotFound, "the session is not open in Baaz, so there is nothing loaded to compact"));
        };
        let provider = runtime.read(cx).provider_kind();
        if !crate::providers::capability_state(provider, provider::Capability::CompactSession).allows_attempt() {
            let reason = crate::providers::gate(provider, provider::Capability::CompactSession).unwrap_or_else(|| "Compacting is not available on this provider.".into());
            return Err(refuse(Code::ProviderUnavailable, reason));
        }
        self.agent_defer(target, Deferred::Compact { focus }, cx)
    }

    /// `session_continue_in`: the Continue in… confirm for the person, on
    /// another provider Baaz knows.
    fn agent_continue_in(&mut self, target: &str, params: &Value, cx: &mut Context<Self>) -> Result<Value, String> {
        let Some(named) = text(params, "provider") else {
            return Err(refuse(Code::BadArgument, "name the provider to continue in (agents_available lists them)"));
        };
        let Some(to) = ProviderId::parse_known(&named) else {
            return Err(refuse(Code::BadArgument, format!("unknown provider `{named}` (agents_available lists them)")));
        };
        let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), target, cx) else {
            return Err(refuse(Code::NotFound, "the session is not open in Baaz"));
        };
        let (from, has_turns) = {
            let rt = runtime.read(cx);
            (rt.provider_kind(), rt.has_turns())
        };
        if from == to {
            return Err(refuse(Code::BadArgument, format!("this session already runs on {}", to.label())));
        }
        if !has_turns {
            return Err(refuse(Code::BadArgument, "nothing to continue yet: the session has no turns"));
        }
        self.agent_defer(target, Deferred::ContinueIn { to }, cx)
    }

    /// Run `what` on `target` now when its turn is not running, else when
    /// it ends. Answers what will happen.
    fn agent_defer(&mut self, target: &str, what: Deferred, cx: &mut Context<Self>) -> Result<Value, String> {
        let running = self.registry.find_runtime(self.active.as_ref(), target, cx).is_some_and(|rt| rt.read(cx).is_sending());
        let when = if running { "when this turn ends" } else { "now" };
        let state = match &what {
            Deferred::Compact { .. } => format!("compacting {when}; the session shows Context compacted"),
            Deferred::Archive => format!("archived {when}; it comes back from Settings › Archived, and the person gets Undo"),
            Deferred::ContinueIn { to } => format!("the person is asked to confirm Continue in {} {when}; nothing moves until they do", to.label()),
        };
        if !running {
            self.run_deferred(target.to_owned(), what, cx);
            return Ok(json!({"session": target, "state": state}));
        }
        let id = target.to_owned();
        self.tasks.push(cx.spawn(async move |this, cx| {
            for _ in 0..AFTER_TURN_TICKS {
                cx.background_executor().timer(AFTER_TURN_TICK).await;
                let done = this
                    .update(cx, |this, cx| {
                        match this.registry.find_runtime(this.active.as_ref(), &id, cx) {
                            // Closed meanwhile (archived, deleted): nothing to do.
                            None => true,
                            Some(rt) if rt.read(cx).is_sending() => false,
                            Some(_) => {
                                this.run_deferred(id.clone(), what.clone(), cx);
                                true
                            }
                        }
                    })
                    .unwrap_or(true);
                if done {
                    return;
                }
            }
            crate::baaz_log!("own session: {id}'s turn never ended; {what:?} not done");
        }));
        Ok(json!({"session": target, "state": state}))
    }

    /// Carry out a deferred command on `id`, whose turn is not running.
    fn run_deferred(&mut self, id: String, what: Deferred, cx: &mut Context<Self>) {
        crate::baaz_log!("own session: {what:?} on {id} for its agent");
        match what {
            Deferred::Compact { focus } => {
                if let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), &id, cx) {
                    runtime.update(cx, |rt, cx| rt.compact_with(focus, cx));
                }
            }
            // As `/archive` does: the row's id (a chain's head), and the
            // newest remaining session opens in place of an open one.
            Deferred::Archive => {
                let head = self.chain_head(&id, cx);
                self.run_on_main(cx, move |this, window, cx| this.archive_session(head, Some(window), cx));
            }
            // The confirm only over the session the person is looking at;
            // elsewhere a toast offers to open it (the person then picks
            // Continue in… themselves).
            Deferred::ContinueIn { to } => {
                if self.active_id(cx).as_deref() == Some(id.as_str()) {
                    self.show_handoff_confirm(id, to, cx);
                } else {
                    let title = format!("{} asks to continue in {}", self.shown_name(&id, cx), to.label());
                    self.overlays.update(cx, |o, cx| {
                        o.toast_open(title, "Open it, then choose Continue in….", &id, cx);
                    });
                }
            }
        }
    }
}
