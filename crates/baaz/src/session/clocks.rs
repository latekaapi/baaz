//! The clocks a session keeps: the question countdown and the retry
//! backoff, both ticked here because MSP sends durations and never deadlines.
//!
//! Part of [`SessionRuntime`]; see [`crate::session`] for what the
//! entity owns and why these are its own files.

use super::*;

impl SessionRuntime {
    // ---------------------------------------------------------------- clocks

    /// Notice a countdown that has started, and start (or stop) the 1 s clock.
    ///
    /// MSP sends durations, never deadlines — an `autoResolutionMs` and a
    /// `retryDelayMs` — so the moment each one was observed is the app's to
    /// remember and the countdown is the app's to derive.
    pub(super) fn observe_clocks(&mut self, cx: &mut Context<Self>) {
        let side = self.store.side();
        let pending: Vec<String> = side.pending_prompts.keys().cloned().collect();
        let retry = side.retry.as_ref().map(|r| format!("{}:{}", r.turn_id, r.attempt));
        for id in &pending {
            self.asks.question_started.entry(id.clone()).or_insert_with(crate::clock::now_instant);
        }
        self.asks.question_started.retain(|id, _| pending.contains(id));
        match retry {
            Some(key) => {
                if self.asks.retry_started.as_ref().map(|(k, _)| k.as_str()) != Some(key.as_str()) {
                    self.asks.retry_started = Some((key, crate::clock::now_instant()));
                }
            }
            None => self.asks.retry_started = None,
        }
        let wanted = !self.asks.question_started.is_empty() || self.asks.retry_started.is_some();
        match (wanted, self.asks.countdown.is_some()) {
            (true, false) => self.start_countdown(cx),
            (false, true) => self.asks.countdown = None,
            _ => {}
        }
    }

    /// One frame a second while anything is counting down. Deliberately not the
    /// 250 ms turn ticker: a countdown that changes once a second has no
    /// business waking the window four times as often.
    pub(super) fn start_countdown(&mut self, cx: &mut Context<Self>) {
        self.asks.countdown = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(COUNTDOWN_TICK).await;
            let alive = this.update(cx, |this, cx| {
                cx.emit(RuntimeEvent::Changed);
                !this.asks.question_started.is_empty() || this.asks.retry_started.is_some()
            });
            if !matches!(alive, Ok(true)) {
                return;
            }
        }));
    }

    /// How long each pending question has left, keyed by its block id.
    pub(super) fn countdowns(&self) -> HashMap<String, (u64, u64)> {
        let side = self.store.side();
        let mut out = HashMap::new();
        for (input_id, request) in &side.pending_prompts {
            let Some(total) = request.auto_resolve_ms else { continue };
            let Some(started) = self.asks.question_started.get(input_id) else { continue };
            let remaining = total.saturating_sub(crate::clock::elapsed_since(*started).as_millis() as u64);
            for question in &request.questions {
                out.insert(format!("{input_id}:{}", question.id), (remaining, total));
            }
        }
        out
    }

    /// What stands in this conversation for the person to answer, for the
    /// needs-you banner: [`Self::waiting_on_you`], and the questions this
    /// session's workers asked, which its own turn does not wait for.
    pub(super) fn cards_for_you(&self) -> Option<(usize, usize)> {
        let (approvals, questions) = self.waiting_on_you().unwrap_or_default();
        let questions = questions + self.asks.escalations.len();
        (approvals + questions > 0).then_some((approvals, questions))
    }

    /// Whether anything is waiting on the person.
    /// New-provider approvals live beside the fold's, not inside it, so
    /// both counts join here — a Codex approval waiting below must light
    /// the same banner a legacy one does.
    pub(super) fn waiting_on_you(&self) -> Option<(usize, usize)> {
        // The side's pending approvals and the taps the lane parked can name
        // the same approval (Muse sends both): count each id once.
        let side = self.store.side();
        // Cards that are the whole prompt count as the one prompt they are.
        let questions = side.pending_prompts.len() + usize::from(!self.carded_questions().is_empty());
        let mut ids: HashSet<&str> = side.pending_approvals.keys().map(String::as_str).collect();
        let external = self.asks.external_approvals.pending();
        ids.extend(external.iter().map(|approval| approval.id.as_str()));
        let approvals = ids.len();
        (approvals + questions > 0).then_some((approvals, questions))
    }

    /// What question card `card` asks, in its own words on one line.
    pub(super) fn question_words(&self, card: &str) -> Option<String> {
        let session = self.session()?;
        session.turns.iter().rev().flat_map(|turn| turn.blocks().iter().rev()).find_map(|block| match block {
            aui_protocol::Block::Question { id, prompt, answer: None, .. } if id == card && !prompt.trim().is_empty() => Some(prompt.split_whitespace().collect::<Vec<_>>().join(" ")),
            _ => None,
        })
    }

    /// Of the `waiting` cards, the one the banner speaks of and goes to: the
    /// first that has no answer gathered yet (the step a prompt of several
    /// questions shows).
    pub(super) fn first_waiting<'a>(&self, mut waiting: impl Iterator<Item = &'a str>) -> Option<&'a str> {
        let steps = self.wizards();
        waiting.find(|id| steps.get(*id).is_none_or(|(_, showing)| *showing))
    }

    /// The live retry row's data: attempt, bound, what is left of the backoff,
    /// and the reason the provider gave.
    pub(super) fn retry_countdown(&self) -> Option<(u32, u32, u64, String)> {
        let retry = self.store.side().retry.clone()?;
        let started = self.asks.retry_started.as_ref()?.1;
        let remaining = retry.delay_ms.saturating_sub(crate::clock::elapsed_since(started).as_millis() as u64);
        Some((retry.attempt, retry.max_attempts, remaining, retry.reason))
    }
}
