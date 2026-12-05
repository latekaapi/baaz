//! The boot session: `--session <id>` (or `latest`) resumes one session as
//! the window opens, and a scripted run (`--send`, `--steps`, `probe` builds
//! only) gets a session to act on. An ordinary launch resumes the session it
//! last landed on (docs/90 9.3).
//!
//! Part of [`Harness`]; see [`crate::app`] for what the entity owns.

use super::*;

/// What [`Harness::ensure_boot_session`] should do about the boot session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BootDecision {
    /// Open the boot session now: `--session <id>` resumes and anything
    /// else starts, all without waiting for `session/list`.
    Open,
    /// `--session latest` cannot resolve until the list lands: wait for it.
    WaitForList,
    /// Nothing to do: a session is open or on its way, the boot was already
    /// attempted, the wire is down, or nothing scripted wants a session.
    Idle,
}

/// The inputs [`boot_decision`] reads, bundled so the decision stays a plain
/// function of named state.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BootState<'a> {
    /// A session view is already open.
    pub active: bool,
    /// A `session/start` round-trip is still in flight.
    pub switch_pending: bool,
    /// The boot session was already attempted once.
    pub attempted: bool,
    /// The wire child exists.
    pub connected: bool,
    /// The `--session` argument, if given.
    pub session_arg: Option<&'a str>,
    /// A `--send` turn is waiting for a session.
    pub send: bool,
    /// A `--steps` list is waiting for a session.
    pub steps_pending: bool,
    /// That list starts its own session (`new` up front): booting one
    /// eagerly ahead of it opened two sessions for one action.
    pub steps_begin_with_new: bool,
    /// The session list has landed at least once.
    pub sessions_loaded: bool,
}

/// The boot-session decision, in pure form: at most one attempt, only on a
/// live wire, and `latest` alone waits for the list — everything else the
/// wire and a project can already answer. A `--steps` list headed by `new`
/// starts its own session, so booting one ahead of it is never wanted:
/// boot plus the head's `new` opened two sessions (two `provider lane open`
/// lines, two sidebar rows) for one action.
pub(crate) fn boot_decision(state: BootState<'_>) -> BootDecision {
    if state.active || state.switch_pending || state.attempted {
        return BootDecision::Idle;
    }
    if !state.connected {
        return BootDecision::Idle;
    }
    if state.session_arg == Some("latest") && !state.sessions_loaded {
        return BootDecision::WaitForList;
    }
    if state.session_arg.is_none() && !state.send && !state.steps_pending {
        return BootDecision::Idle;
    }
    if state.session_arg.is_none() && state.steps_begin_with_new {
        return BootDecision::Idle;
    }
    BootDecision::Open
}

/// What an ordinary launch does with the session it last landed on
/// (docs/90 9.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestoreDecision {
    /// Its row is shown: resume it.
    Resume,
    /// Archived, hidden or gone: open nothing (the empty state).
    Skip,
    /// No row yet and the list has not landed: ask again on the next settle.
    Wait,
}

/// The restore decision, in pure form. `row` is the saved session's row as
/// `(hidden, archived)` when the list holds one; `loaded` is whether the
/// session list has landed (until it does, a missing row may still come).
pub(crate) fn restore_decision(row: Option<(bool, bool)>, loaded: bool) -> RestoreDecision {
    match row {
        Some((false, false)) => RestoreDecision::Resume,
        Some(_) => RestoreDecision::Skip,
        None if loaded => RestoreDecision::Skip,
        None => RestoreDecision::Wait,
    }
}

impl Harness {
    /// docs/90 9.3: note `session_id` as the session a relaunch resumes.
    /// Staged, not written: a switch costs no file write, and the next
    /// layout write or the quit carries it. A local draft (scripted chrome)
    /// is no session to come back to.
    pub(crate) fn remember_last_session(&mut self, session_id: &str, cx: &mut gpui::App) {
        if super::open::is_local_draft(session_id) || crate::runtime::captures() {
            return;
        }
        if crate::layout::Layout::get(cx).last_session.as_deref() != Some(session_id) {
            let id = session_id.to_owned();
            crate::layout::Layout::stage(cx, |layout| layout.last_session = Some(id));
        }
    }

    /// docs/90 9.9 (F-152): a draft staged its provisional id on landing;
    /// when its open answers under the id the child minted (Codex's thread
    /// id, any adapter that names its own), the session a relaunch resumes
    /// follows it — the provisional id never gets a row, so a relaunch read
    /// it as gone and opened nothing. Staged like any landing.
    pub(crate) fn rekey_last_session(&mut self, old: &str, new: &str, cx: &mut gpui::App) {
        if crate::layout::Layout::get(cx).last_session.as_deref() == Some(old) {
            let id = new.to_owned();
            crate::layout::Layout::stage(cx, |layout| layout.last_session = Some(id));
        }
    }

    /// docs/90 9.3 (rule 10): a session that is deleted, archived or hidden
    /// stops being the one a relaunch resumes. Every forgetting path calls
    /// this: [`Self::set_override`] / [`Self::set_overrides`] (every flag
    /// edit) and [`Self::forget_sessions`] (delete, archive, hide).
    pub(crate) fn forget_last_session_if(&mut self, gone: impl Fn(&str) -> bool, cx: &mut gpui::App) {
        if crate::layout::Layout::get(cx).last_session.as_deref().is_some_and(gone) {
            crate::layout::Layout::update(cx, |layout| layout.last_session = None);
        }
    }

    /// docs/90 9.3 (F-005): an ordinary launch — no `--session`, `--send`
    /// or `--steps`, not offline, not a replay or a capture — resumes the
    /// session it last landed on, once, when its row is shown. Archived,
    /// hidden or gone: the empty state, as before. Anything the person
    /// opened first wins.
    fn restore_last_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_state.boot_session_attempted
            || self.args.session.is_some()
            || self.args.send.is_some()
            || self.boot_steps_pending()
            || self.args.offline
            || self.args.replay.is_some()
            || crate::runtime::captures()
        {
            return;
        }
        let Some(id) = crate::layout::Layout::get(cx).last_session.clone() else {
            self.open_state.boot_session_attempted = true;
            return;
        };
        if self.active.is_some() || self.open_state.switch_pending || self.open_state.pending_id.is_some() {
            self.open_state.boot_session_attempted = true;
            return;
        }
        if !self.providers.shared_ready() {
            return;
        }
        let list = self.session_list.read(cx);
        let row = list.sessions.iter().find(|entry| entry.id == id).map(|entry| (entry.hidden || entry.side_marker, entry.archived));
        match restore_decision(row, list.sessions_loaded) {
            RestoreDecision::Wait => {}
            RestoreDecision::Skip => {
                self.open_state.boot_session_attempted = true;
                crate::baaz_log!("relaunch: the last session is archived, hidden or gone; nothing reopens");
                crate::layout::Layout::update(cx, |layout| layout.last_session = None);
            }
            RestoreDecision::Resume => {
                self.open_state.boot_session_attempted = true;
                crate::baaz_log!("relaunch: resuming the last session {id}");
                self.resume(id, window, cx);
            }
        }
    }

    /// Open the boot session without waiting for `session/list`: a scripted
    /// run's new session needs only the wire and a project, and an explicit
    /// `--session <id>` resumes without the list too. Only `--session
    /// latest` waits for it. Runs at most once per boot: the named session
    /// is consumed, and the unnamed path is guarded by the in-flight switch.
    pub(in crate::app) fn ensure_boot_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match boot_decision(BootState {
            active: self.active.is_some(),
            switch_pending: self.open_state.switch_pending,
            attempted: self.open_state.boot_session_attempted,
            connected: self.providers.shared_ready(),
            session_arg: self.args.session.as_deref(),
            send: self.args.send.is_some(),
            steps_pending: self.boot_steps_pending(),
            steps_begin_with_new: self.boot_steps_begin_with_new(),
            sessions_loaded: self.session_list.read(cx).sessions_loaded,
        }) {
            BootDecision::Idle => {
                self.restore_last_session(window, cx);
                return;
            }
            BootDecision::WaitForList => return,
            BootDecision::Open => {}
        }
        self.open_state.boot_session_attempted = true;
        self.open_boot_session(window, cx);
    }

    /// `--session <id>` (or `latest`): open one session at boot, once the list
    /// has arrived. Consumed, so a later refresh does not re-open it.
    pub(in crate::app) fn open_boot_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wanted) = self.args.session.take() else {
            // A scripted turn or a scripted capture with no session named needs
            // somewhere to go — unless one is already on its way: the list
            // reply calls this too, and must not start a second session
            // behind the one [`Self::ensure_boot_session`] issued.
            if (self.args.send.is_some() || self.boot_steps_pending())
                && self.active.is_none()
                && !self.open_state.switch_pending
            {
                self.new_session(window, cx);
            }
            return;
        };
        let id = if wanted == "latest" {
            // The list arrives `updatedAt` descending, and the sidebar sorts on
            // the same field, so the newest row is the head of the grouping.
            self.session_list.read(cx).sessions.iter().filter(|e| !e.hidden).max_by_key(|e| e.updated).map(|e| e.id.clone())
        } else {
            Some(wanted)
        };
        if let Some(id) = id {
            self.resume(id, window, cx);
        }
    }

    /// Whether a `--steps` list waits for a session (never without the
    /// `probe` feature, which has no `--steps`).
    fn boot_steps_pending(&self) -> bool {
        #[cfg(feature = "probe")]
        return crate::steps::steps_need_a_session(&self.args.steps);
        #[cfg(not(feature = "probe"))]
        false
    }

    /// Whether that list starts its own session with `new` up front.
    fn boot_steps_begin_with_new(&self) -> bool {
        #[cfg(feature = "probe")]
        return crate::steps::steps_begin_with_new(&self.args.steps);
        #[cfg(not(feature = "probe"))]
        false
    }
}
