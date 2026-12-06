//! The one shape every wire call in this app has: run the blocking request on
//! the background executor, then come back to the entity with the result.
//!
//! Every provider request blocks — a Muse transport call, a provider
//! adapter's `send` — so none of them may be issued from the UI thread. The pattern that follows from
//! that — `background_spawn` the request, `cx.spawn` a foreground task, push
//! it onto the entity's `tasks` so it dies with the entity, `await` the call
//! and hand the result to `update` — used to be retyped at some forty sites
//! across `app.rs` and `session.rs` (finding `app-core-14`). [`WireCall`] is
//! that pattern, written once: a call site now says only **what the request
//! is** and **what to do with its result**.
//!
//! ```ignore
//! let client = self.client.clone()?;
//! self.wire_call(cx, move || client.account_read(), |this, result, cx| match result {
//!     Ok(state) => this.apply_account(state, cx),
//!     Err(error) => { /* … */ }
//! });
//! ```
//!
//! Two variants, because two kinds of completion exist:
//!
//! * [`WireCall::wire_call`] returns through `update`, which is what a
//!   completion that only touches the entity needs.
//! * [`WireCall::wire_call_in`] returns through `update_in`, for the
//!   completions that also need a [`Window`] — clearing a field, moving the
//!   focus, opening a session.
//!
//! Nothing else changes: the closure that used to be the body of the `update`
//! is the closure passed here, error handling included, and a completion that
//! arrives after the entity is gone is still dropped rather than panicking.
//!
//! The sites this does **not** cover are the ones that are not a request:
//! the event pump, the `--steps` loops, the timers behind the undo window,
//! the retry backoff and the two tickers, and the fire-and-forget
//! `account/loginCancel`.

use std::cell::RefCell;
use std::future::Future as _;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use futures::channel::oneshot;
use gpui::{App, AppContext as _, BackgroundExecutor, Context, Global, Task, Window};
use provider::{Ack, Command, ProviderError};

/// One connected provider, shared with every background command task.
/// [`provider::Provider::send`] is blocking, so the handle only ever travels onto the
/// background executor (see [`ProviderCall`]).
///
/// The connection serializes ordinary commands. Interrupt and hang-up can
/// reach the attached child while a command is still awaiting its reply.
pub type SharedProvider = Arc<provider::ProviderConnection>;

/// Tracks background hang-ups even after their runtimes leave the registry.
#[derive(Clone)]
pub(crate) struct LaneReaper {
    executor: BackgroundExecutor,
    pending: Rc<RefCell<Vec<oneshot::Receiver<()>>>>,
}

impl Global for LaneReaper {}

impl LaneReaper {
    pub(crate) fn for_app(cx: &mut App) -> Self {
        if let Some(reaper) = cx.try_global::<Self>() {
            return reaper.clone();
        }
        let reaper = Self { executor: cx.background_executor().clone(), pending: Default::default() };
        cx.set_global(reaper.clone());
        reaper
    }

    pub(crate) fn start(&self, lanes: impl IntoIterator<Item = SharedProvider>) {
        let mut pending = self.pending.borrow_mut();
        pending.retain_mut(|receiver| matches!(receiver.try_recv(), Ok(None)));
        for lane in lanes {
            let (done, finished) = oneshot::channel();
            pending.push(finished);
            self.executor.spawn(async move {
                lane.shutdown();
                let _ = done.send(());
            }).detach();
        }
    }

    pub(crate) fn wait(&self, deadline: Instant, cx: &App) {
        let pending = self.pending.take();
        let _ = cx.foreground_executor().block_with_timeout(
            deadline.saturating_duration_since(Instant::now()),
            futures::future::join_all(pending),
        );
    }
}

/// The background-call-then-update shape, for any entity that keeps its
/// foreground tasks in a `Vec<Task<()>>`.
///
/// Implementors hand over that vector and get both variants for free; there
/// is deliberately no other method, because there is deliberately no other
/// way to reach the wire.
pub trait WireCall: Sized + 'static {
    /// Where a foreground completion task is parked so it dies with the
    /// entity. Dropping the entity drops the task, which is what makes an
    /// in-flight request harmless.
    fn wire_tasks(&mut self) -> &mut Vec<Task<()>>;

    /// Run `work` on the background executor and hand its result to `then`
    /// on the UI thread, inside the entity's `update`.
    fn wire_call<T, W, F>(&mut self, cx: &mut Context<Self>, work: W, then: F)
    where
        T: Send + 'static,
        W: FnOnce() -> T + Send + 'static,
        F: FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    {
        self.wire_future(cx, async move { work() }, then);
    }

    /// Run a request that may await another background operation first.
    fn wire_future<T, W, F>(&mut self, cx: &mut Context<Self>, work: W, then: F)
    where
        T: Send + 'static,
        W: std::future::Future<Output = T> + Send + 'static,
        F: FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    {
        let call = cx.background_spawn(work);
        let task = cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |this, cx| then(this, result, cx));
        });
        park(self.wire_tasks(), task);
    }

    /// [`Self::wire_call`] for a completion that needs the window: the same
    /// call, returning through `update_in`.
    fn wire_call_in<T, W, F>(&mut self, cx: &mut Context<Self>, work: W, then: F)
    where
        T: Send + 'static,
        W: FnOnce() -> T + Send + 'static,
        F: FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    {
        let call = cx.background_spawn(async move { work() });
        let task = cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update_in(cx, |this, window, cx| then(this, result, window, cx));
        });
        park(self.wire_tasks(), task);
    }
}

/// Park `task` in `tasks`, first dropping the ones already finished once the
/// list is long: nothing ever removed them, so a long-lived entity kept one
/// finished task per wire call it ever made (perf audit 2026-10-16).
///
/// Each parked task is polled at most once to completion with a no-op
/// waker; nothing else awaits these tasks, so the waker it replaces is
/// never one anybody listens on.
fn park(tasks: &mut Vec<Task<()>>, task: Task<()>) {
    const PRUNE_AT: usize = 64;
    if tasks.len() >= PRUNE_AT {
        let mut context = std::task::Context::from_waker(futures::task::noop_waker_ref());
        tasks.retain_mut(|parked| std::pin::Pin::new(parked).poll(&mut context).is_pending());
    }
    tasks.push(task);
}

/// Issue a neutral [`Command`] on the background executor and come back
/// through `update`, with the provider's [`Ack`] or refusal.
///
/// This is [`WireCall`] with the request fixed: [`provider::Provider::send`] blocks
/// like every wire call, so the command runs inside [`WireCall::wire_call`]
/// — the UI thread issues the intent and never waits — and the capability
/// gate runs there too, before any adapter code. A completion that arrives
/// after the entity is gone is dropped rather than panicking, exactly as
/// before.
///
/// Every provider-lane command a session sends goes through
/// [`ProviderCall::provider_call`] (`SessionRuntime::provider_send`).
pub trait ProviderCall: WireCall {
    /// Run `command` through [`provider::Provider::send`] on the background executor
    /// and hand its result to `then` on the UI thread.
    fn provider_call<F>(
        &mut self,
        cx: &mut Context<Self>,
        provider: SharedProvider,
        command: Command,
        then: F,
    )
    where
        F: FnOnce(&mut Self, Result<Ack, ProviderError>, &mut Context<Self>) + 'static,
    {
        self.wire_call(
            cx,
            move || provider.send(command),
            then,
        );
    }
}

/// Every entity that can reach the wire can issue a [`Command`]: there is
/// deliberately no other way to send one.
impl<T: WireCall> ProviderCall for T {}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    use super::*;
    use provider::scripted::ScriptedProvider;
    use provider::{ConnectInfo, Provider, SubmissionPart};

    /// A minimal entity holding foreground tasks, so the test drives the
    /// real [`ProviderCall`] shape rather than a retyped copy of it.
    struct Probe {
        tasks: Vec<Task<()>>,
        seen: Option<Result<String, String>>,
    }

    impl WireCall for Probe {
        fn wire_tasks(&mut self) -> &mut Vec<Task<()>> {
            &mut self.tasks
        }
    }

    /// `provider_call` issues the [`Command`] on the background executor
    /// and returns its ack through `update` — driven here by an adapter
    /// that is not `provider-muse`.
    #[gpui::test]
    fn a_command_goes_out_and_its_ack_comes_back(cx: &mut gpui::TestAppContext) {
        let mut provider = Provider::new(ScriptedProvider::new());
        provider.connect(&ConnectInfo::new("baaz", "0.1.0")).expect("connect");
        let provider = Arc::new(provider::ProviderConnection::new(provider));

        let vc = cx.add_empty_window();
        let probe = vc.update(|_, cx| cx.new(|_| Probe { tasks: Vec::new(), seen: None }));
        vc.update(|_, cx| {
            probe.update(cx, |probe, cx| {
                probe.provider_call(
                    cx,
                    Arc::clone(&provider),
                    Command::SubmitInput {
                        request_id: "r-1".into(),
                        session_id: "s-scripted".into(),
                        parts: vec![SubmissionPart::Text("hello".into())],
                        display_text: None,
                        effort: None,
                    },
                    |probe, result, _| {
                        probe.seen = Some(match result {
                            Ok(Ack::TurnAccepted { turn_id, .. }) => Ok(turn_id),
                            Ok(other) => Err(format!("wrong ack: {other:?}")),
                            Err(error) => Err(error.to_string()),
                        });
                    },
                );
            });
        });
        vc.run_until_parked();

        let seen = vc.update(|_, cx| probe.read(cx).seen.clone());
        assert_eq!(seen, Some(Ok("a-latest".to_owned())));
    }

    /// The gate refuses through the same shape: an `Unavailable`
    /// capability comes back as the typed refusal, never `Ok`.
    #[gpui::test]
    fn a_refusal_comes_back_through_the_same_shape(cx: &mut gpui::TestAppContext) {
        let mut provider = Provider::new(ScriptedProvider::new());
        provider.connect(&ConnectInfo::new("baaz", "0.1.0")).expect("connect");
        let provider = Arc::new(provider::ProviderConnection::new(provider));

        let vc = cx.add_empty_window();
        let probe = vc.update(|_, cx| cx.new(|_| Probe { tasks: Vec::new(), seen: None }));
        vc.update(|_, cx| {
            probe.update(cx, |probe, cx| {
                probe.provider_call(
                    cx,
                    Arc::clone(&provider),
                    // One the stand-in still refuses (it forks since docs/85
                    // 16.3).
                    Command::CompactSession { request_id: "r-9".into(), session_id: "s".into(), through_turn: None, focus: None },
                    |probe, result, _| {
                        probe.seen = Some(match result {
                            Err(error) if error.is_unsupported() => {
                                Ok(error.capability().unwrap_or("?").into())
                            }
                            Err(error) => Err(error.to_string()),
                            Ok(ack) => Err(format!("must refuse, not answer {ack:?}")),
                        });
                    },
                );
            });
        });
        vc.run_until_parked();

        let seen = vc.update(|_, cx| probe.read(cx).seen.clone());
        assert_eq!(seen, Some(Ok("compact-session".to_owned())));
    }

    /// Finished wire tasks are dropped once the list is long: two hundred
    /// completed calls leave a short list, and every completion still ran.
    #[gpui::test]
    fn finished_wire_tasks_do_not_pile_up(cx: &mut gpui::TestAppContext) {
        let vc = cx.add_empty_window();
        let probe = vc.update(|_, cx| cx.new(|_| Probe { tasks: Vec::new(), seen: None }));
        let landed = std::rc::Rc::new(std::cell::Cell::new(0usize));
        for _ in 0..200 {
            let landed = landed.clone();
            vc.update(|_, cx| {
                probe.update(cx, |probe, cx| {
                    probe.wire_call(cx, || (), move |_, (), _| landed.set(landed.get() + 1));
                });
            });
            vc.run_until_parked();
        }
        assert_eq!(landed.get(), 200, "every completion landed");
        let parked = vc.update(|_, cx| probe.read(cx).tasks.len());
        assert!(parked <= 64, "finished tasks were dropped, {parked} still parked");
    }
}
