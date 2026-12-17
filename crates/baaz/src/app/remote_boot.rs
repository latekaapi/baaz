//! Attach the phone companion's bridge to the window without a field: the
//! bridge is a gpui global ([`crate::remote::bridge::RemoteGlobal`]). The
//! window hands it the session list and the live runtimes, tells it which
//! sessions left or took their real id, opens in the background what a
//! phone asks for, and shows each phone action as a toast.

use super::*;
use crate::remote::bridge::{OpenWork, RemoteAction, RemoteBridge};
use baaz_remote::wire::Op;

/// What a phone did, in the toast's words: the op, never its content.
pub(crate) fn remote_action_words(op: &str) -> &'static str {
    match op {
        "decide" => "answered a request",
        "answer" => "answered a question",
        "plan" => "answered a plan",
        "send" => "sent a message",
        "stop" => "stopped a turn",
        "new_session" => "started a session",
        "set_model" => "changed a model",
        "set_effort" => "changed an effort level",
        "set_mode" => "changed a mode",
        "set_plan" => "turned plan mode on or off",
        "rename" => "renamed a session",
        "archive" => "archived a session",
        "unarchive" => "brought back a session",
        "move" => "moved a session",
        _ => "did something",
    }
}

impl Harness {
    /// Make the bridge, feed it this window's list and runtimes, and
    /// connect as the runtime seam allows (never in a capture or a test).
    pub(crate) fn boot_remote(&mut self, cx: &mut Context<Self>) {
        let bridge = RemoteBridge::ensure(cx);
        let list = self.session_list.clone();
        let overlays = self.overlays.clone();
        let root = cx.weak_entity();
        bridge.update(cx, |bridge, cx| {
            bridge.observe_list(list, cx);
            bridge.set_on_action(move |action: RemoteAction, cx: &mut App| {
                let words = remote_action_words(action.op);
                let device = if action.device.is_empty() { "Your phone".to_owned() } else { action.device };
                overlays.update(cx, |overlays, cx| {
                    overlays.toast(format!("{device} {words}"), "From your phone", cx);
                });
            });
            bridge.set_on_open(move |work: OpenWork, cx: &mut App| {
                // Out of the bridge's update: the open reads and writes the window.
                let root = root.clone();
                cx.defer(move |cx| {
                    let _ = root.update(cx, |harness, cx| harness.remote_open(work, cx));
                });
            });
            let relay = bridge.file().relay_url.clone();
            bridge.connect(crate::runtime::remote_relay(relay), cx);
        });
        // The keep-awake switch, a pairing or a removal can change what holds the Mac awake.
        cx.observe(&bridge, |this, _, cx| this.update_keep_awake(cx)).detach();
        self.remote_sync(cx);
    }

    /// The live runtimes now: the bridge hears each one's changes.
    pub(crate) fn remote_sync(&self, cx: &mut Context<Self>) {
        let Some(bridge) = RemoteBridge::global(cx) else { return };
        let runtimes = self.registry.runtimes(self.active.as_ref(), cx);
        bridge.update(cx, |bridge, cx| bridge.sync_runtimes(&runtimes, cx));
    }

    /// Sessions that left the list leave the phones too.
    pub(crate) fn remote_forget(&self, sessions: &[String], cx: &mut Context<Self>) {
        let Some(bridge) = RemoteBridge::global(cx) else { return };
        bridge.update(cx, |bridge, _| sessions.iter().for_each(|sid| bridge.forget(sid)));
    }

    /// A provisional id became the session's real one.
    pub(crate) fn remote_rekey(&self, old: &str, new: &str, cx: &mut Context<Self>) {
        let Some(bridge) = RemoteBridge::global(cx) else { return };
        bridge.update(cx, |bridge, cx| bridge.rekey(old, new, cx));
    }

    /// A phone's words to a session no runtime holds, or its new session:
    /// opened in the background like a worker (never activated, so what the
    /// person is looking at stays), then sent; the phone hears the id.
    pub(crate) fn remote_open(&mut self, work: OpenWork, cx: &mut Context<Self>) {
        let cmd_id = work.cmd_id().to_owned();
        if self.window_sync.handle.is_none() {
            return remote_landed(&cmd_id, Err(()), cx);
        }
        let landing = cmd_id.clone();
        let land = move |this: &mut Self, opened: Result<String, String>, text: String, cx: &mut Context<Self>| {
            let runtime = opened.as_ref().ok().and_then(|sid| this.registry.find_runtime(this.active.as_ref(), sid, cx));
            if let Some(runtime) = &runtime {
                runtime.update(cx, |rt, cx| rt.send_or_queue(text, cx));
            }
            this.remote_sync(cx);
            remote_landed(&landing, opened.ok().filter(|_| runtime.is_some()).ok_or(()), cx);
        };
        match work {
            OpenWork::Resume { sid, text, .. } => {
                // Opened on the Mac meanwhile: it is live, so send there.
                if self.registry.find_runtime(self.active.as_ref(), &sid, cx).is_some() {
                    return land(self, Ok(sid), text, cx);
                }
                // The mode the session last stood in, as a resumed goal does,
                // but never wider than a session the phone starts: the
                // person is away, so Full access would run with nobody asked.
                let list = self.session_list.read(cx);
                let kept = list.overrides.get(&sid).and_then(|meta| crate::projects::parse_standing(meta.mode.as_deref()?)).unwrap_or_default().0;
                let row = list.sessions.iter().find(|row| row.id == sid);
                let project = row.and_then(|row| row.project.clone()).or_else(|| list.overrides.get(&sid).and_then(|meta| meta.project.clone()));
                let provider = row.map(|row| row.provider).unwrap_or(crate::providers::ProviderId::Codex);
                let cap = phone_start_mode(&list.projects, project.as_deref().unwrap_or_default(), provider);
                let mode = narrower(kept, cap);
                self.run_on_main(cx, move |this, window, cx| {
                    this.reopen_worker(&sid, mode, move |this, opened, cx| land(this, opened, text, cx), window, cx);
                });
            }
            OpenWork::Manage { op, .. } => {
                let sid = op.sid().unwrap_or_default().to_owned();
                let result = self.remote_manage(&op, cx);
                self.remote_sync(cx);
                if let Some(bridge) = RemoteBridge::global(cx) {
                    bridge.update(cx, |bridge, cx| bridge.managed(&cmd_id, &sid, result, cx));
                }
            }
            OpenWork::New { project_id, folder, provider, model, prompt, effort, mode, .. } => {
                let Some(provider_id) = crate::providers::ProviderId::parse_known(&provider) else {
                    return remote_landed(&cmd_id, Err(()), cx);
                };
                // The phone's pick, checked by the gate, and narrowed here
                // again: never wider than the project's phone default.
                let cap = phone_start_mode(&self.session_list.read(cx).projects, &project_id, provider_id);
                let mode = mode.as_deref().and_then(crate::remote::live::phone_mode).map_or(cap, |picked| narrower(picked, cap));
                let effort = effort.as_deref().and_then(crate::projects::parse_effort);
                let workspace = folder.to_string_lossy().into_owned();
                self.run_on_main(cx, move |this, window, cx| {
                    this.open_worker(
                        provider_id,
                        model,
                        mode,
                        Some(project_id),
                        workspace,
                        move |this, opened, cx| {
                            // The level rides the first turn, as a pick on the Mac would.
                            if let (Some(effort), Ok(sid)) = (effort, opened.as_ref()) {
                                if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), sid, cx) {
                                    runtime.update(cx, |rt, cx| rt.set_effort(Some(effort), cx));
                                }
                            }
                            land(this, opened, prompt, cx)
                        },
                        window,
                        cx,
                    );
                });
            }
        }
    }
}

use crate::remote::live::phone_start_mode;

impl Harness {
    /// A phone's rename, archive, bring-back or move, by the row menu's own
    /// verbs. Each is checked by what it left: the Mac's refusals show as
    /// its own toasts, and the phone hears fixed words.
    fn remote_manage(&mut self, op: &Op, cx: &mut Context<Self>) -> Result<(), &'static str> {
        let archived = |this: &Self, sid: &str, cx: &mut Context<Self>| this.session_list.read(cx).overrides.get(sid).is_some_and(|meta| meta.archived);
        match op {
            Op::Rename { sid, name } => {
                // Not `rename_session`: that closes the Mac's own rename
                // field, which the person may be typing in.
                let name = name.trim().to_owned();
                self.set_override(sid, |meta| meta.name = Some(name).filter(|n| !n.is_empty()), cx);
                Ok(())
            }
            Op::Archive { sid } => {
                // No window: archiving the open session leaves the Mac's
                // centre empty rather than opening another one under the
                // person.
                self.archive_session(sid.clone(), None, cx);
                if archived(self, sid, cx) { Ok(()) } else { Err("It is working or held by its lead: stop it, then archive") }
            }
            Op::Unarchive { sid } => {
                self.unarchive_session(sid.clone(), cx);
                if archived(self, sid, cx) { Err("It could not be brought back") } else { Ok(()) }
            }
            Op::Move { sid, project_id } => {
                if self.move_session_to_project(sid, Some(project_id.clone()), cx) { Ok(()) } else { Err("It cannot move to that project") }
            }
            _ => Err("This Mac cannot do that"),
        }
    }
}

/// How much a mode lets run without asking: Full access most, Read-only
/// least.
fn reach(mode: aui_protocol::PermissionMode) -> u8 {
    use aui_protocol::PermissionMode;
    match mode {
        PermissionMode::AllowAll => 3,
        PermissionMode::OnRequest => 2,
        PermissionMode::PromptUnmatched => 1,
        PermissionMode::DenyUnmatched => 0,
    }
}

/// Of two modes, the one that lets less run unasked.
pub(crate) fn narrower(a: aui_protocol::PermissionMode, b: aui_protocol::PermissionMode) -> aui_protocol::PermissionMode {
    if reach(a) <= reach(b) {
        a
    } else {
        b
    }
}

fn remote_landed(cmd_id: &str, sid: Result<String, ()>, cx: &mut App) {
    if let Some(bridge) = RemoteBridge::global(cx) {
        bridge.update(cx, |bridge, cx| bridge.landed(cmd_id, sid, cx));
    }
}

#[cfg(test)]
mod tests {
    /// A mode a phone wakes a session in is never wider than the cap.
    #[test]
    fn a_woken_mode_is_never_wider_than_the_cap() {
        use aui_protocol::PermissionMode::*;
        assert_eq!(super::narrower(AllowAll, OnRequest), OnRequest);
        assert_eq!(super::narrower(DenyUnmatched, OnRequest), DenyUnmatched, "a narrower kept mode stays");
        assert_eq!(super::narrower(OnRequest, PromptUnmatched), PromptUnmatched, "a narrower project default wins");
    }

    /// Every op a phone acts with has its own words on the Mac's toast;
    /// none falls through to the catch-all.
    #[test]
    fn every_phone_action_has_its_words() {
        for op in ["decide", "answer", "plan", "send", "stop", "new_session", "set_model", "set_effort", "set_mode", "set_plan", "rename", "archive", "unarchive", "move"] {
            assert_ne!(super::remote_action_words(op), "did something", "{op}");
        }
    }
}
