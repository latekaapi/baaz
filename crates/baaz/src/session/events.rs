//! What a session's history and prompts do besides the transcript: the
//! created-files index, the prompt history, restored prompts, and paging a
//! lane's history in.
//!
//! Part of [`SessionRuntime`]; see [`crate::session`] for what the
//! entity owns and why these are its own files.

use super::*;

/// Time between opening a session and receiving the last page of its history.
#[derive(Default)]
pub(super) enum Backfill {
    #[default]
    Idle,
    // Paint the loading row before the resume ack starts paging.
    Loading,
    Paging { first: bool, stale_retried: bool },
}

impl Backfill {
    fn mark_loading(&mut self) {
        if matches!(self, Self::Idle) {
            *self = Self::Loading;
        }
    }

    pub(super) fn is_loading(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    fn start(&mut self) -> bool {
        if matches!(self, Self::Paging { .. }) {
            return false;
        }
        *self = Self::Paging { first: true, stale_retried: false };
        true
    }

    fn retry_stale(&mut self) -> bool {
        let Self::Paging { stale_retried, .. } = self else { return false };
        !std::mem::replace(stale_retried, true)
    }

    /// Whether this was the first page, or no paging is in flight.
    fn page_landed(&mut self, last: bool) -> Option<bool> {
        let Self::Paging { first, .. } = self else { return None };
        let first = std::mem::take(first);
        if last {
            *self = Self::Idle;
        }
        Some(first)
    }
}

impl SessionRuntime {
    // ---------------------------------------------------------------- events

    /// A completed turn's created files, into the search index's `files_fts`.
    ///
    /// "Files we created" is what the search palette means by it: the
    /// workspace-relative targets of this session's write/edit tool calls.
    /// The sqlite insert runs on the background executor. The first settle
    /// this view sees sweeps the whole fold (history it opened with was
    /// never recorded by this window); every later settle scans only the
    /// turns from the one the previous settle ended on — a whole-session
    /// sweep per finished turn was O(turns) on the UI thread, plus a
    /// `realpath` per created file (speed S4). Recording is an upsert, so
    /// the overlap of one turn is harmless.
    pub(super) fn record_created_files(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.store.session() else { return };
        let from = self.attachments.created_file_start(session.turns.len());
        let turns = &session.turns[from..];
        let mut records = Vec::new();
        let mut workspace: Option<String> = None;
        for block in turns.iter().flat_map(|turn| turn.blocks()) {
            let aui_protocol::Block::ToolCall { kind, target, .. } = block else { continue };
            let Some(verb) = search::created_target(kind, target) else { continue };
            let Some(path) = search::relativize(&self.workspace, target) else { continue };
            let workspace = workspace.get_or_insert_with(|| crate::projects::canonical_str(&self.workspace)).clone();
            records.push(search::FileRecord {
                path,
                session_id: self.session_id.clone(),
                kind: verb.to_owned(),
                // The folder's own name only: a session view knows its
                // workspace, not the projects store, and a rename is rare
                // enough not to be worth carrying the store down here.
                project: search::project_terms(Some(&workspace), None),
                workspace,
            });
        }
        if records.is_empty() {
            return;
        }
        let work = move || {
            let _ = search::with_writer(|connection| search::record_files(connection, &records));
        };
        self.wire_call(cx, work, |_this, (), _cx| {});
    }

    /// This workspace's prompt history, read off the UI thread (finding P4).
    ///
    /// Called once when the view opens; the whole-file JSON round-trip never
    /// runs on the UI thread any more.
    pub fn load_history(&mut self, cx: &mut Context<Self>) {
        let key = self.workspace.clone();
        self.wire_call(cx, move || history::read(&key), |this: &mut Self, entries, _cx| {
            // Nothing draws the cursor (only ↑/↓ read it): no redraw.
            this.recall.history.set(entries);
        });
    }

    /// Append a sent prompt to the history off the UI thread (finding P4).
    ///
    /// The cursor updates when the write lands; a prompt sent before that
    /// still reached the wire first — history is a convenience, not a record.
    pub(super) fn append_history(&mut self, text: String, cx: &mut Context<Self>) {
        // A comment steered without words is no prompt to bring back.
        if text.trim().is_empty() {
            return;
        }
        let key = self.workspace.clone();
        self.wire_call(cx, move || history::append(&key, &text), |this: &mut Self, entries, _cx| {
            this.recall.history.set(entries);
        });
    }

    /// A retraction or an unqueue handed the prompt back; put it in the
    /// composer, where it came from.
    ///
    /// `set_value` needs a `Window`, which a wire event never holds, so the
    /// text is parked here and the next frame picks it up — the same trick the
    /// gallery's mock uses for deferred focus.
    pub(super) fn restore_prompt(&mut self, text: String, cx: &mut Context<Self>) {
        // docs/90 7.1: only the person's own words come back. A
        // message Baaz, a lead or another session sent (a wake, a nudge, a
        // brief) is ended by a retract, never put in the composer as if the
        // person had typed it.
        if baaz_core::origin::parse(&text).is_some() {
            crate::baaz_log!("restore_prompt: a framed message is not the person's; not restored");
            return;
        }
        self.recall.pending_prompt = Some(match self.recall.pending_prompt.take() {
            Some(refused @ RestoredPrompt::Refused(_)) => RestoredPrompt::Refused(refused.with_draft(&text)),
            _ => RestoredPrompt::IfEmpty(text),
        });
        cx.emit(RuntimeEvent::Changed);
    }

    /// Put this submission back ahead of any chips added while awaiting its ack.
    pub(super) fn restore_refused_draft(&mut self, draft: Draft, annotations: Vec<crate::sent::SentAnnotations>, cx: &mut Context<Self>) {
        let text = self.attachments.restore(draft, annotations);
        if baaz_core::origin::parse(&text).is_none() {
            let text = self.recall.pending_prompt.take().map(|prompt| prompt.with_draft(&text)).unwrap_or(text);
            self.recall.pending_prompt = Some(RestoredPrompt::Refused(text));
        }
        cx.emit(SessionEvent::DraftChanged);
        cx.emit(RuntimeEvent::Changed);
    }

    /// A view opened for an existing session starts loading its history on
    /// its very first frame — never the new-session hero.
    /// Called synchronously on the open path before any paint (the resume
    /// ack and its `backfill` land frames later); the hero stays reachable
    /// only for proven-new sessions and for backfills that complete with
    /// zero turns.
    pub fn mark_history_loading(&mut self, cx: &mut Context<Self>) {
        self.backfill.mark_loading();
        cx.emit(RuntimeEvent::Changed);
    }
}

impl SessionRuntime {
    /// Page a lane's history in, oldest first: the backfill for a session
    /// its provider opened without items (Muse resumes metadata-only and
    /// pages, so a long transcript draws page by page instead of after one
    /// huge answer). Each page's deltas arrive on the lane in order with the
    /// live stream; the ack only says where the next page starts. The first
    /// page cues the tail pin ([`SessionEvent::HistoryReady`]); a stale
    /// history is retried once, as the provider asks.
    pub fn backfill_lane(&mut self, cx: &mut Context<Self>) {
        if !self.backfill.start() {
            return;
        }
        cx.emit(RuntimeEvent::Changed);
        self.backfill_lane_page(None, FIRST_PAGE_LIMIT, cx);
    }

    fn backfill_lane_page(&mut self, cursor: Option<String>, limit: u32, cx: &mut Context<Self>) {
        crate::log::trace_mark("page-request");
        let command = ProviderCommand::PageTranscript {
            session_id: self.session_id.clone(),
            after: cursor.clone(),
            limit,
            backward: false,
        };
        self.provider_send(command, cx, move |this, result, cx| {
            // The page itself lands on the lane, its deltas first and then
            // `TranscriptPaged` (see `lane_page_landed`): the ack only
            // reports a page that failed.
            let next = match result {
                Ok(_) => return,
                Err(error) => {
                    if error.hint() == provider::RefusalHint::StaleHistory && this.backfill.retry_stale() {
                        crate::baaz_log!("backfill page hit a stale history; retrying once");
                        this.backfill_lane_page(cursor, limit, cx);
                        return;
                    }
                    if error.hint() == provider::RefusalHint::StaleHistory {
                        this.report_provider_error(&error, cx);
                    } else {
                        // What arrived so far stays; the loading row stands
                        // down and the tail pins.
                        crate::baaz_log!("backfill page failed: {error}");
                    }
                    None
                }
            };
            this.lane_page_landed(next, cx);
        });
    }

    /// A page of the lane's backfill has landed in the transcript: cue the
    /// tail pin after the first, then page on from `next`, or stand the
    /// loading row down at the end.
    pub(super) fn lane_page_landed(&mut self, next: Option<String>, cx: &mut Context<Self>) {
        let Some(first) = self.backfill.page_landed(next.is_none()) else { return };
        cx.emit(RuntimeEvent::EntriesAppended);
        if first {
            crate::log::trace_mark("HistoryReady");
            cx.emit(SessionEvent::HistoryReady);
        }
        match next {
            Some(next) => self.backfill_lane_page(Some(next), PAGE_LIMIT, cx),
            None => {
                let turns = self.session().map_or(0, |session| session.turns.len());
                crate::baaz_log!("history paged in: session={} turns={turns}", self.session_id);
                if !first {
                    cx.emit(SessionEvent::HistoryRead);
                }
            }
        }
        cx.emit(RuntimeEvent::Changed);
    }
}

/// Capture loaders for the render-cache bench (`render.rs`), kept here so
/// the wire types stay in the files that already speak them (the seam
/// ratchet, `tests/seam_ratchet.rs`).
/// Capture loaders for the render-cache bench (`render.rs`): a capture's
/// raw lines, and one turn of it renamed, folded through the same
/// translation Muse uses.
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) mod bench_support {
    use std::path::{Path, PathBuf};

    // The cache benchmark replays saved Muse wire captures.
    use provider_muse::replay::Folder;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/msp").join(name)
    }

    /// The whole capture as the neutral events a lane would deliver.
    pub(crate) fn capture_events(name: &str) -> (Folder, Vec<provider::ProviderEvent>) {
        let mut folder = Folder::new();
        let text = std::fs::read_to_string(fixture(name)).expect("capture is readable");
        let events = text.lines().filter_map(|line| line.strip_prefix("<-- ")).flat_map(|body| folder.fold_line(body)).collect();
        (folder, events)
    }

    /// The raw `<--` bodies of one turn of a capture.
    pub(crate) fn last_turn_lines(name: &str, turn: &str) -> Vec<String> {
        let text = std::fs::read_to_string(fixture(name)).expect("capture is readable");
        let needle = format!("\"{turn}\"");
        text.lines().filter_map(|line| line.strip_prefix("<-- ")).filter(|body| body.contains(&needle)).map(str::to_owned).collect()
    }

    /// `lines` as a new turn `n` (every id the fold keys on made unique),
    /// folded on `folder`.
    pub(crate) fn renamed_turn(folder: &mut Folder, lines: &[String], n: usize) -> Vec<provider::ProviderEvent> {
        lines
            .iter()
            .enumerate()
            .flat_map(|(j, body)| {
                let mut body = body
                    .replace("t-stress-300", &format!("t-bench-{n}"))
                    .replace("i-stress-", &format!("i-bench-{n}-"))
                    .replace("call_stress_300", &format!("call_bench_{n}"));
                if let Some(at) = body.find("\"v:stress:") {
                    let end = body[at + 1..].find('"').map(|e| at + 1 + e).unwrap_or(at);
                    body.replace_range(at..=end, &format!("\"v:bench:{n}:{j}\""));
                }
                folder.fold_line(&body)
            })
            .collect()
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    //! The queue strip's reclaims, steering and the billing guard, driven on
    //! a Muse session over a stub `muse serve` that logs every request: the
    //! view's commands reach the real hub and client, and what the hub would
    //! report back (a queued row, a reclaimed prompt) is folded in as the
    //! neutral events it sends. No network, no sign-in, no model.
    use crate::test_support::*;
    use super::*;
    use gpui::Entity;
    use std::time::{Duration, Instant};

    const STUB_SERVE: &str = r#"#!/usr/bin/env python3
import sys, json
log = open(sys.argv[-1], "a", buffering=1)
fail_steer = "fail-steer" in sys.argv
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
    except Exception:
        continue
    log.write(line + "\n")
    rid = req.get("id")
    if rid is None:
        continue
    method = req.get("method")
    params = req.get("params") or {}
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"experimentalApi": False, "grantedCapabilities": ["userShell"], "museHome": "/tmp/stub", "platformFamily": "unix", "platformOs": "macos", "schema": {"fingerprint": "stub", "version": 1}, "serverInfo": {"name": "stub-muse", "version": "1.4.11"}, "userAgent": "stub"}}
    elif method == "session/resume":
        session = {"sessionId": params.get("sessionId"), "path": "", "status": "idle", "activeTurnId": None, "createdAt": "2026-10-16T00:00:00Z", "updatedAt": "2026-10-16T00:00:00Z", "workspaceRoot": None, "providerId": None, "modelId": None, "turnCount": 1, "forkedFrom": None}
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"session": session, "viewCursor": "v:1", "history": {"mode": "none", "items": None, "noneReason": "excluded"}, "pendingRequests": []}}
    elif method == "turn/steer" and fail_steer:
        resp = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32000, "message": "commandRejected: missing_run", "data": {"kind": "commandRejected", "reason": "missing_run"}}}
    elif method == "turn/start":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"commandId": params.get("commandId"), "disposition": "started", "startedNewTurn": True, "status": "accepted", "turnId": "t-" + str(params.get("commandId"))}}
    elif method == "session/setApprovalMode":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"commandId": params.get("commandId"), "status": "accepted", "applyOutcome": "completed", "effectiveMode": {"mode": params.get("mode"), "source": "approvalReconfigure", "lastCommandId": params.get("commandId")}}}
    elif method in ("turn/unqueue", "turn/steer"):
        tid = params.get("turnId", params.get("expectedTurnId"))
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"commandId": params.get("commandId"), "status": "accepted", "turnId": tid}}
    else:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

    struct StubServe {
        dir: std::path::PathBuf,
        log: std::path::PathBuf,
    }

    impl Drop for StubServe {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl StubServe {
        fn start(name: &str, extra: &[&str]) -> (provider_muse::MuseHub, StubServe) {
            let dir = std::env::temp_dir().join(format!(
                "baaz-unqueue-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_nanos()
            ));
            std::fs::create_dir_all(&dir).expect("stub dir");
            let prog = dir.join("stub-serve");
            std::fs::write(&prog, STUB_SERVE).expect("stub script");
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).expect("stub chmod");
            }
            let log = dir.join("wire.log");
            let mut args: Vec<String> = extra.iter().map(|s| (*s).to_owned()).collect();
            args.push(log.to_string_lossy().into_owned());
            let hub = provider_muse::MuseHub::spawn_stand_in(prog, args).expect("stub spawn");
            (hub, StubServe { dir, log })
        }

        fn requests(&self) -> Vec<serde_json::Value> {
            let text = std::fs::read_to_string(&self.log).unwrap_or_default();
            text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
        }

        fn saw(&self, method: &str) -> Option<serde_json::Value> {
            self.requests().into_iter().find(|v| v.get("method").and_then(|m| m.as_str()) == Some(method))
        }

        /// The text parts a `turn/steer` request carried, in order.
        fn steer_texts(&self) -> Vec<String> {
            self.requests()
                .into_iter()
                .filter(|v| v.get("method").and_then(|m| m.as_str()) == Some("turn/steer"))
                .flat_map(|v| v.pointer("/params/input").and_then(|i| i.as_array()).cloned().unwrap_or_default())
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()).map(str::to_owned))
                .collect()
        }

        /// The modes `session/setApprovalMode` was asked for, in order.
        fn modes(&self) -> Vec<String> {
            self.requests()
                .into_iter()
                .filter(|v| v.get("method").and_then(|m| m.as_str()) == Some("session/setApprovalMode"))
                .filter_map(|v| v.pointer("/params/mode").and_then(|m| m.as_str()).map(str::to_owned))
                .collect()
        }
    }

    /// What the hub reports for `s-1`, folded into the view.
    fn report(view: &Entity<SessionView>, vc: &mut gpui::VisualTestContext, events: Vec<provider::ProviderEvent>) {
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(events, cx))));
    }

    /// The hub's report of a reclaimed queued turn (`t-q`); `echoed` is
    /// whether the server's `turn/unqueued` carried the command id back.
    fn unqueued(echoed: bool) -> provider::ProviderEvent {
        provider::ProviderEvent::PromptRestored {
            session_id: "s-1".into(),
            turn_id: Some("t-q".into()),
            text: if echoed { "the queued words".into() } else { String::new() },
        }
    }

    /// The hub's report of a retracted turn handing its words back.
    fn retracted(text: &str) -> provider::ProviderEvent {
        provider::ProviderEvent::PromptRestored { session_id: "s-1".into(), turn_id: None, text: text.into() }
    }

    /// A turn running, one message queued behind it, its row's button clicked.
    fn queue_and_click(view: &Entity<SessionView>, vc: &mut gpui::VisualTestContext, why: Unqueue, queued_text: &str) {
        let mut side = provider::facts::SessionSide::default();
        side.queued.push(provider::facts::QueuedTurn { turn_id: "t-q".into(), request_id: "c-q".into() });
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, _| rt.remember_command("c-q", queued_text))));
        report(
            view,
            vc,
            vec![
                provider::ProviderEvent::SessionFacts { session_id: "s-1".into(), side },
                provider::ProviderEvent::TurnRunning { session_id: "s-1".into(), turn_id: "t-run".into() },
            ],
        );
        vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).turn.busy(), "the fixture turn is running");
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.unqueue("t-q", why, queued_text.to_owned(), cx)));
        });
    }

    fn wait_for_wire(stub: &StubServe, vc: &mut gpui::VisualTestContext, method: &str) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            vc.run_until_parked();
            if stub.saw(method).is_some() {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {method}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn pending_prompt_of(view: &Entity<SessionView>, vc: &mut gpui::VisualTestContext) -> Option<String> {
        vc.run_until_parked();
        vc.update(|_, cx| view.read(cx).rt(cx).recall.pending_prompt.as_deref().map(str::to_owned))
    }

    /// The reported turn: queue a message, Steer it, the unqueue lands —
    /// `turn/steer` goes out with the exact text, and nothing lands back in
    /// the composer.
    #[gpui::test]
    fn steer_sends_the_reclaimed_text(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (client, stub) = StubServe::start("steer", &[]);
        let vc = cx.add_empty_window();
        let view = open_live_view(vc, client, "/tmp/unqueue-steer");
        queue_and_click(&view, vc, Unqueue::Steer, "the queued words");
        wait_for_wire(&stub, vc, "turn/unqueue");
        report(&view, vc, vec![unqueued(true)]);
        wait_for_wire(&stub, vc, "turn/steer");
        assert_eq!(stub.steer_texts(), vec!["the queued words".to_owned()]);
        assert_eq!(pending_prompt_of(&view, vc), None, "no duplicate in the composer");
        vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).notices.banner_text(), None));
    }

    /// The tick hazard: an unqueue without the command echo still steers,
    /// from the text captured at click time.
    #[gpui::test]
    fn steer_without_command_echo_still_sends(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (client, stub) = StubServe::start("steer-noecho", &[]);
        let vc = cx.add_empty_window();
        let view = open_live_view(vc, client, "/tmp/unqueue-steer-noecho");
        queue_and_click(&view, vc, Unqueue::Steer, "the queued words");
        wait_for_wire(&stub, vc, "turn/unqueue");
        report(&view, vc, vec![unqueued(false)]);
        wait_for_wire(&stub, vc, "turn/steer");
        assert_eq!(stub.steer_texts(), vec!["the queued words".to_owned()]);
        assert_eq!(pending_prompt_of(&view, vc), None, "no duplicate in the composer");
    }

    /// The server rejects the steer: the words land back in the composer
    /// and the banner says why, instead of evaporating.
    #[gpui::test]
    fn rejected_steer_falls_back_to_composer(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (client, stub) = StubServe::start("steer-rejected", &["fail-steer"]);
        let vc = cx.add_empty_window();
        let view = open_live_view(vc, client, "/tmp/unqueue-steer-rejected");
        queue_and_click(&view, vc, Unqueue::Steer, "the queued words");
        wait_for_wire(&stub, vc, "turn/unqueue");
        report(&view, vc, vec![unqueued(true)]);
        wait_for_wire(&stub, vc, "turn/steer");
        let deadline = Instant::now() + Duration::from_secs(15);
        let restored = loop {
            let found = pending_prompt_of(&view, vc);
            if found.is_some() || Instant::now() > deadline {
                break found;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(restored.as_deref(), Some("the queued words"));
        vc.update(|_, cx| assert!(view.read(cx).rt(cx).notices.banner_text().is_some(), "the person sees why"));
    }

    /// The turn ended mid-reclaim: the steer has nowhere to go, so the words
    /// go back in the composer with the reason — synchronously, no wire.
    #[gpui::test]
    fn ended_turn_steer_falls_back_to_composer(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (client, _stub) = StubServe::start("steer-ended", &[]);
        let vc = cx.add_empty_window();
        let view = open_live_view(vc, client, "/tmp/unqueue-steer-ended");
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.steer_text("the queued words".to_owned(), cx))));
        assert_eq!(pending_prompt_of(&view, vc).as_deref(), Some("the queued words"));
        vc.update(|_, cx| {
            let banner = view.read(cx).rt(cx).notices.banner_text().map(str::to_owned).unwrap_or_default();
            assert!(banner.contains("ended"), "the banner says why, got: {banner}");
        });
    }

    /// Ordering hazard, both orders: the unqueue (without echo) and an
    /// unrelated retraction never cross-contaminate — the queued text is
    /// steered and the retracted text is composed.
    #[gpui::test]
    fn unqueued_then_retraction_keeps_both(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (client, stub) = StubServe::start("order-a", &[]);
        let vc = cx.add_empty_window();
        let view = open_live_view(vc, client, "/tmp/unqueue-order-a");
        queue_and_click(&view, vc, Unqueue::Steer, "the queued words");
        wait_for_wire(&stub, vc, "turn/unqueue");
        report(&view, vc, vec![unqueued(false)]);
        wait_for_wire(&stub, vc, "turn/steer");
        assert_eq!(stub.steer_texts(), vec!["the queued words".to_owned()]);
        report(&view, vc, vec![retracted("the retracted words")]);
        assert_eq!(pending_prompt_of(&view, vc).as_deref(), Some("the retracted words"));
    }

    #[gpui::test]
    fn retraction_then_unqueued_keeps_both(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (client, stub) = StubServe::start("order-b", &[]);
        let vc = cx.add_empty_window();
        let view = open_live_view(vc, client, "/tmp/unqueue-order-b");
        queue_and_click(&view, vc, Unqueue::Steer, "the queued words");
        wait_for_wire(&stub, vc, "turn/unqueue");
        report(&view, vc, vec![retracted("the retracted words")]);
        assert_eq!(pending_prompt_of(&view, vc).as_deref(), Some("the retracted words"));
        report(&view, vc, vec![unqueued(false)]);
        wait_for_wire(&stub, vc, "turn/steer");
        assert_eq!(stub.steer_texts(), vec!["the queued words".to_owned()]);
        assert_eq!(pending_prompt_of(&view, vc).as_deref(), Some("the retracted words"), "the steer leaves the composer alone");
    }

    /// Edit restores to the composer — via the captured text, so a missing
    /// echo cannot lose it — and never steers.
    #[gpui::test]
    fn edit_restores_to_composer(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (client, stub) = StubServe::start("edit", &[]);
        let vc = cx.add_empty_window();
        let view = open_live_view(vc, client, "/tmp/unqueue-edit");
        queue_and_click(&view, vc, Unqueue::Edit, "the queued words");
        wait_for_wire(&stub, vc, "turn/unqueue");
        report(&view, vc, vec![unqueued(false)]);
        assert_eq!(pending_prompt_of(&view, vc).as_deref(), Some("the queued words"));
        std::thread::sleep(Duration::from_millis(300));
        vc.run_until_parked();
        assert!(stub.saw("turn/steer").is_none(), "edit never steers");
    }

    /// A-051 (rest): a message the provider queued itself (Muse in plan
    /// mode, or behind its memory tail) started as the server's next turn
    /// once a Stop ended this one. The Stop reclaims it before the
    /// interrupt, and its words wait with the held messages for Send.
    #[gpui::test]
    fn a_stop_holds_what_the_server_queued(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (client, stub) = StubServe::start("stop-holds", &[]);
        let vc = cx.add_empty_window();
        let view = open_live_view(vc, client, "/tmp/unqueue-stop-holds");
        let mut side = provider::facts::SessionSide::default();
        side.queued.push(provider::facts::QueuedTurn { turn_id: "t-q".into(), request_id: "c-q".into() });
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, _| rt.remember_command("c-q", "the queued words"))));
        report(
            &view,
            vc,
            vec![
                provider::ProviderEvent::SessionFacts { session_id: "s-1".into(), side },
                provider::ProviderEvent::TurnRunning { session_id: "s-1".into(), turn_id: "t-run".into() },
            ],
        );
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.person_interrupt(cx))));
        wait_for_wire(&stub, vc, "turn/unqueue");
        report(
            &view,
            vc,
            vec![
                unqueued(true),
                provider::ProviderEvent::SessionFacts { session_id: "s-1".into(), side: Default::default() },
            ],
        );
        assert_eq!(pending_prompt_of(&view, vc), None, "the words wait in the queue, not the composer");
        vc.update(|_, cx| {
            let rt = view.read(cx).rt(cx);
            assert_eq!(rt.turn.held.iter().map(|held| (held.text.as_str(), held.stopped)).collect::<Vec<_>>(), [("the queued words", true)]);
        });
    }

    /// Remove drops silently: nothing in the composer, no banner, the row
    /// gone, nothing more on the wire.
    #[gpui::test]
    fn remove_drops_silently(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (client, stub) = StubServe::start("remove", &[]);
        let vc = cx.add_empty_window();
        let view = open_live_view(vc, client, "/tmp/unqueue-remove");
        queue_and_click(&view, vc, Unqueue::Remove, "the queued words");
        wait_for_wire(&stub, vc, "turn/unqueue");
        report(
            &view,
            vc,
            vec![
                unqueued(true),
                provider::ProviderEvent::SessionFacts { session_id: "s-1".into(), side: Default::default() },
            ],
        );
        assert_eq!(pending_prompt_of(&view, vc), None);
        vc.update(|_, cx| {
            assert_eq!(view.read(cx).rt(cx).notices.banner_text(), None);
            assert_eq!(view.read(cx).rt(cx).store.side().queued.len(), 0, "the row leaves the strip");
        });
        std::thread::sleep(Duration::from_millis(300));
        vc.run_until_parked();
        assert!(stub.saw("turn/steer").is_none(), "remove never steers");
    }

    /// "Send anyway" is the send: the words the billing hold kept back
    /// leave on the press, not on a second Enter (2026-10-17). The hold is
    /// 's: the mode changed since the last send.
    #[gpui::test]
    fn send_anyway_sends_the_held_back_message(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (client, stub) = StubServe::start("send-anyway", &[]);
        let vc = cx.add_empty_window();
        let view = open_live_view(vc, client, "/tmp/send-anyway");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                let id = view.rt(cx).provider_kind();
                baaz_core::billing::reset();
                baaz_core::billing::report(id, Some(baaz_core::billing::BillingMode::Subscription));
                baaz_core::billing::note_sent(id);
                baaz_core::billing::report(id, Some(baaz_core::billing::BillingMode::PerToken));
                view.runtime().clone().update(cx, |rt, cx| rt.send_text("bill me".to_owned(), cx));
            })
        });
        assert_eq!(pending_prompt_of(&view, vc).as_deref(), Some("bill me"), "the guard holds the words back");
        assert!(stub.saw("turn/start").is_none(), "nothing left while the guard blocks");
        assert!(
            vc.update(|_, cx| view.read(cx).rt(cx).notices.billing_hold.clone()).is_some_and(|hold| hold.text.ends_with("Send anyway?")),
            "a held send asks its one question, rather than reading as a dead button"
        );
        vc.update(|window, cx| view.update(cx, |view, cx| view.send_anyway(window, cx)));
        wait_for_wire(&stub, vc, "turn/start");
        let start = stub.saw("turn/start").expect("the press sent a turn");
        assert!(start.to_string().contains("bill me"), "the held-back words are the turn: {start}");
        assert_eq!(vc.update(|_, cx| view.read(cx).rt(cx).notices.banner_text().map(str::to_owned)), None, "the notice leaves with the send");
        assert!(vc.update(|_, cx| view.read(cx).rt(cx).notices.billing_hold.is_none()), "and so does the question");
        let id = vc.update(|_, cx| view.read(cx).rt(cx).provider_kind());
        assert_eq!(baaz_core::billing::check(id), None, "per-token is the expected mode now: the next send is not held");
        baaz_core::billing::reset();
    }

    /// Quick picks never interleave on the wire, and the latest wins: the
    /// one made while another was in flight waits; one superseded while
    /// waiting never goes out.
    #[gpui::test]
    fn quick_mode_picks_run_one_at_a_time_and_the_latest_wins(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (client, stub) = StubServe::start("mode-serial", &[]);
        let vc = cx.add_empty_window();
        let view = open_live_view(vc, client, "/tmp/mode-serial");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.set_mode(PermissionMode::AllowAll, cx));
                view.runtime().clone().update(cx, |rt, cx| rt.set_mode(PermissionMode::PromptUnmatched, cx));
                view.runtime().clone().update(cx, |rt, cx| rt.set_mode(PermissionMode::DenyUnmatched, cx));
            })
        });
        let deadline = Instant::now() + Duration::from_secs(15);
        while stub.modes().len() < 2 {
            vc.run_until_parked();
            assert!(Instant::now() < deadline, "timed out: {:?}", stub.modes());
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(200));
        vc.run_until_parked();
        // Read-only is Ask's wire mode in the read-only profile.
        assert_eq!(stub.modes(), ["allowAll", "promptUnmatched"], "the superseded Ask pick never went out");
        let profiles: Vec<String> = stub
            .requests()
            .iter()
            .filter(|v| v["method"] == "session/resume")
            .filter_map(|v| v.pointer("/params/permissionProfile/id").or(v.pointer("/params/permissionProfile")).map(|p| p.to_string()))
            .collect();
        assert!(profiles.last().is_some_and(|p| p.contains(":read-only")), "the last pick is the one in force: {profiles:?}");
    }
}
