//! Attach the terminal service to its window without owning the window.

use super::*;

impl TerminalService {
    pub(super) fn attach(&mut self, cx: &mut Context<Harness>) -> Task<()> {
        let root = cx.weak_entity();
        // When the agent opens a URL the Browser pane opens on it — never
        // focused, so the person's keyboard stays where it was while they
        // watch. Deferred for the same re-entrancy reason as the dock hook
        // below: the hook runs inside `drain`, inside a Harness update.
        //
        // Every hook holds the Harness weakly: the service is a field of the
        // Harness, so a strong handle here would keep both alive forever and
        // the service's drop (which removes the socket file) would never
        // run. A hook that fires after the Harness is gone does nothing,
        // and the caller hears the tools are unavailable.
        let browser_harness = root.clone();
        self.page_tools.set_browser_open_hook(move |cx: &mut App, session: String| {
            let harness = browser_harness.clone();
            cx.defer(move |cx| {
                let _ = harness.update(cx, |harness, cx| harness.open_browser_for_agent(&session, cx));
            });
        });
        // The pane tools, answered on the UI thread
        // after the drain that queued them (same re-entrancy rule).
        let pane_harness = root.clone();
        self.set_pane_hook(move |cx: &mut App, call| {
            let harness = pane_harness.clone();
            cx.defer(move |cx| {
                let _ = harness.update(cx, |harness, cx| harness.pane_tool_call(call, cx));
            });
        });
        // , 12.1: a command through the terminal tools, judged
        // by the calling session's mode and what the person allowed it.
        let ask_harness = root.clone();
        self.set_ask_hook(move |cx: &mut App, ask| {
            let harness = ask_harness.clone();
            cx.defer(move |cx| {
                let _ = harness.update(cx, |harness, cx| harness.terminal_ask(ask, cx));
            });
        });
        // Session_read reads a session's live runtime too.
        let turns_harness = root.clone();
        self.set_live_turns_hook(move |cx: &mut App, session: String, reply| {
            let harness = turns_harness.clone();
            cx.defer(move |cx| {
                let live = harness
                    .update(cx, |harness, cx| {
                        let runtime = harness.registry.find_runtime(harness.active.as_ref(), &session, cx)?;
                        runtime.read(cx).session().map(|session| session.turns.clone())
                    })
                    .ok()
                    .flatten();
                reply(live);
            });
        });
        let tabs_harness = root.clone();
        self.page_tools.set_browser_tabs_hook(move |cx: &mut App, call| {
            let harness = tabs_harness.clone();
            cx.defer(move |cx| {
                let _ = harness.update(cx, |harness, cx| harness.agent_tabs_call(call, cx));
            });
        });
        // When the agent runs something the terminal shows where it sits —
        // never focused, so the person's keyboard stays where it was while
        // they watch (`reveal_terminal_for_agent`).
        let activity_harness = root.clone();
        self.set_activity_hook(move |cx: &mut App, session: Option<&str>| {
            // Deferred to the end of the effect cycle, so it lands after the
            // `drain` (run inside a Harness update) that reported the
            // activity.
            let harness = activity_harness.clone();
            let session = session.map(str::to_owned);
            cx.defer(move |cx| {
                let _ = harness.update(cx, |harness, cx| harness.reveal_terminal_for_agent(session.as_deref(), cx));
            });
        });
        // The service's requests queue on socket threads; this pump runs
        // them on the UI thread until the window is gone. A pass is one
        // `drain`: queued tools answer and waiting runs are polled, so a
        // long run never stalls a frame. Passes come every 15 ms only while
        // something waits (100 ms for a long command); otherwise the pump sleeps until a socket thread
        // queues a job (a 2 s fallback pass covers anything that slipped
        // past the signal).
        let mut woken = self.take_wake();
        cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            // The print the last pass drew from: a change made between passes
            // (a turn's end settling its asks) redraws on the
            // next pass too, not only one a drain makes.
            let mut seen: Option<u64> = None;
            // Who waited on the person at a page then: a session that starts
            // or stops waiting updates its row.
            let mut waiting: Vec<String> = Vec::new();
            // Who used another app then (docs/99 cu): the same for its row.
            let mut using: Vec<(String, String)> = Vec::new();
            loop {
                let pace = match this.update(cx, |this, _| this.terminal_service.pace()) {
                    Ok(pace) => pace,
                    Err(_) => return,
                };
                match woken.as_mut() {
                    Some(rx) if pace.is_none() => {
                        let timer = cx.background_executor().timer(std::time::Duration::from_secs(2));
                        futures::pin_mut!(timer);
                        let closed = matches!(futures::future::select(rx.next(), timer).await, futures::future::Either::Left((None, _)));
                        while rx.try_recv().is_ok() {}
                        if closed {
                            // A closed signal would answer at once forever:
                            // fall back to the timer.
                            woken = None;
                        }
                    }
                    _ => cx.background_executor().timer(pace.unwrap_or(std::time::Duration::from_millis(15))).await,
                }
                let alive = this.update(cx, |this, cx| {
                    let print = |this: &crate::app::Harness| this.terminal_service.page_tools.activity_print().wrapping_add(this.terminal_service.desktop_activity_print().rotate_left(32));
                    let before = seen.unwrap_or_else(|| print(this));
                    this.drain_agent_tools(cx);
                    // The line and the task folders follow the agent's page
                    // and desktop work: a window at rest draws nothing until
                    // told.
                    let now = print(this);
                    if now != before {
                        cx.notify();
                    }
                    seen = Some(now);
                    let asking = this.terminal_service.page_tools.sessions_asking();
                    if asking != waiting {
                        for session in waiting.iter().chain(&asking) {
                            this.sync_row_live(session, false, cx);
                        }
                        waiting = asking;
                    }
                    let now_using = this.terminal_service.desktop_using();
                    if now_using != using {
                        let changed: std::collections::BTreeSet<String> = using.iter().chain(&now_using).map(|(session, _)| session.clone()).collect();
                        for session in &changed {
                            this.sync_row_live(session, false, cx);
                        }
                        using = now_using;
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
    }
}
