//! Probe-only window boot for replay and offline captures.

use super::*;
use crate::auth::Identity;

impl Harness {
    /// Draw an offline sample or open a replay in time for the first frame.
    pub(super) fn capture_boot(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.args.replay.is_some() {
            // `--replay`: a capture, folded, with no child and no credential.
            // The shell is the point — the transcript is what is being looked
            // at — so the auth probe is skipped rather than faked into a login.
            self.auth = Auth::SignedIn(Identity {
                lane: provider::AccountLane::AccountLogin,
                name: "Replay".into(),
                email: String::new(),
            });
            self.hub.update(cx, |hub, _| hub.mute_capture_banner());
            // The capture opens here, while the root is built, so the first
            // frame draws the folded rows and measures them (it used to open
            // from that frame's render). Deferred, it landed after
            // `open_window` had drawn frame one: an offscreen capture window
            // draws no other frame before the shot, so the rows stayed at
            // their estimated heights and a `wheel:` step at a fixed delay
            // scrolled estimates — the jump-pill captures lost their pill.
            self.open_replay(window, cx);
            return true;
        }
        if self.args.offline {
            // `--no-connect`: draw the chrome without starting a child.
            // `--login` picks the sample state.
            self.auth = Auth::SignedOut;
            self.hub.update(cx, |hub, _| hub.unavailable("not connected".into()));
            self.apply_login_sample(window, cx);
            // No list reply will ever come: the lanes are scripted, so the
            // sidebar settles on what it has (a scripted fixture, or nothing)
            // instead of drawing skeleton rows for a listing that never lands
            // — the same settling `muse_unavailable` does when the wire dies.
            if self.args.sidebar_fixture.is_some() {
                self.apply_sidebar_fixture(cx);
            }
            self.session_list.update(cx, |list, _| list.sessions_loaded = true);
            self.session_list.update(cx, |list, _| list.index_loaded = true);
            self.invalidate_list(cx);
            return true;
        }
        false
    }

    /// `--replay`: open one session out of a capture file, once, while the
    /// root is built (`Harness::new`), so frame one draws the folded rows.
    fn open_replay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.args.replay.take() else { return };
        // The open-at-length mark (docs/51 M): parse and fold the whole
        // capture, then the first frame that draws it.
        crate::log::trace_reset();
        crate::log::trace_mark("replay-open");
        let at_rest = crate::runtime::captures();
        // The capture's own root when it names one: the replayed row groups
        // where a live session of that root would.
        let workspace = sidebar::replay_workspace(&path)
            .map(|root| projects::canonical_str(&root))
            .unwrap_or_else(|| self.workspace(cx));
        // `--bench` through the shell drives the stream itself, event by
        // event, so the view opens in bench-replay state instead of folding
        // the capture at once.
        let bench = self.args.bench_shell;
        // Anything else folds through the registry: the provider whose own
        // recording it is reads it (docs/82 5.7), and the session is that
        // provider's — unless the flag already names it in its own words (a
        // route).
        let replayed = (!bench).then(|| std::fs::read_to_string(&path).map(|text| crate::providers::replay(&text)));
        let provider = match &replayed {
            Some(Ok(Some((id, _)))) if crate::providers::ProviderId::resolve(&self.args.provider).ok() != Some(*id) => {
                id.as_str().to_owned()
            }
            _ => self.args.provider.clone(),
        };
        let overlays = self.overlays.clone();
        let capture = self.capture.clone();
        // The capture names its own session; this id is a placeholder the view
        // replaces the moment the first line is folded.
        let view = cx.new(|cx| {
            let host = SessionHost { provider_id: provider, workspace, overlays, capture, terminal_host: None };
            let mut view = SessionView::new("replay".to_owned(), host, window, cx);
            view.set_at_rest(at_rest);
            let failed = |error: String, view: &mut SessionView, cx: &mut Context<SessionView>| {
                view.runtime().clone().update(cx, |rt, cx| rt.show_banner(&format!("{}: {error}", path.display()), cx));
            };
            match replayed {
                // The bench drives a Muse-format capture event by event.
                None => match provider_muse::replay::Capture::load(&path) {
                    Ok(capture) => {
                        let id = capture.session_id().unwrap_or_else(|| "bench".to_owned());
                        view.runtime().clone().update(cx, |rt, cx| rt.begin_bench_replay(id, capture.sent, cx));
                    }
                    Err(error) => failed(error.to_string(), &mut view, cx),
                },
                Some(Ok(Some((_, replay)))) => view.runtime().clone().update(cx, |rt, cx| rt.load_replay(replay, cx)),
                Some(Ok(None)) => failed("no registered provider reads this recording".to_owned(), &mut view, cx),
                Some(Err(error)) => failed(error.to_string(), &mut view, cx),
            }
            view.runtime().clone().update(cx, |rt, cx| rt.load_history(cx));
            view
        });
        crate::log::trace_mark("replay-folded");
        crate::log::trace_arm_first_frame();
        self.registry.resubscribe(Some(&view), cx);
        self.push_branch_counts(cx);
        // The replayed row stands for the capture's own turns: without them
        // the empty filter reads it as a turn-less session and drops it the
        // moment it is not the open one — so switching sessions in a replay
        // window would shrink the list under the scroll (the click moved
        // `-1262 → -1198` on the clamp, not on the reveal).
        let mut replayed = SessionEntry::replayed(&view.read(cx).rt(cx).session_id, &path, &self.session_list.read(cx).projects);
        // A title Baaz already stored for this capture (a rename, or the
        // transcript-derived title an earlier open wrote) names the row the
        // way it names a live one. Without this only the first open in a
        // state dir showed the transcript's title: `title_from_transcript`
        // below sees the stored one and stops, and the row kept the file
        // name on every later open (the `jump-pill` capture flake).
        if let Some(label) = sidebar::label_ladder(self.session_list.read(cx).overrides.get(&replayed.id), None, None) {
            replayed.label = label.to_owned();
        }
        replayed.named = self.session_list.read(cx).overrides.get(&replayed.id).is_some_and(|meta| meta.name.is_some());
        replayed.turns = view.read(cx).rt(cx).session().map(|s| s.turns.len() as u64).unwrap_or(0);
        // The replayed row stands for the folded capture, and no wire event
        // will ever sync it the way `session/list` does live: read the open
        // session's own words off the view here — the same overlay
        // `render_row_detail` applies every frame.
        {
            let view = view.read(cx);
            let (approval, question) = view.rt(cx).row_pending();
            if approval.is_some() {
                replayed.approval_command = approval;
            }
            if question.is_some() {
                replayed.pending_question = question;
            }
            if replayed.last_ask.as_deref().map(str::trim).is_none_or(|s| s.is_empty()) {
                replayed.last_ask = view.rt(cx).last_user_text();
            }
            if replayed.description.trim().is_empty() {
                if let Some(summary) = view.rt(cx).last_summary_text() {
                    replayed.description = summary;
                }
            }
        }
        self.session_list.update(cx, |list, _| list.sessions = vec![replayed]);
        // A scripted sidebar joins the replayed row, as if the wire had
        // listed it beside the capture.
        self.apply_sidebar_fixture(cx);
        // The replay's one row is the whole list, and there is no index
        // to wait for: both have landed.
        self.session_list.update(cx, |list, _| list.sessions_loaded = true);
        self.session_list.update(cx, |list, _| list.index_loaded = true);
        self.invalidate_list(cx);
        // A replayed window has no wire, but the search palette still needs
        // the host's session index: read it (read-only) and rebuild `search.db`
        // so `--steps search:<query>` screenshots show session hits.
        self.load_index(cx);
        self.overlays.update(cx, |o, cx| { o.close(crate::overlay_stack::LayerKind::PageMenu, cx); });
        self.active = Some(view);
        // The replayed session is current, so its agent routes may drive
        // the terminal (D53): register it for this window's project root.
        // Live lanes register on their own open paths (T2 owns those).
        let replayed = self
            .active
            .as_ref()
            .map(|view| view.read(cx))
            .map(|view| (view.rt(cx).session_id.clone(), view.rt(cx).provider_kind()));
        if let Some((session_id, provider)) = replayed {
            let root = self
                .current_project(cx)
                .map(|project| project.root.clone())
                .unwrap_or_else(|| self.args.workspace.clone());
            self.register_terminal_session(&session_id, root, provider.as_str(), cx);
        }
        // The capture is already folded, and no wire event will ever run
        // `title_from_transcript` for it: without this the replayed row
        // keeps the file's name even when the transcript knows better.
        if let Some(view) = self.active.clone() {
            let runtime = view.read(cx).runtime().clone();
            self.title_from_transcript(&runtime, cx);
        }
        // `--session <id>`: the live boot opens it once the list arrives
        // (`load_sessions`), and a replay window has no list reply — so the
        // landed fixture is the arrival it waits for. A run with no session
        // named keeps the replayed view. Only once the replay is `active`:
        // called before, a run with `--steps` saw no session and opened an
        // empty draft over the replay, and the header named the draft ("New
        // session") above the replayed transcript.
        self.open_boot_session(window, cx);
        self.maybe_run_steps(window, cx);
        cx.notify();
    }
}
