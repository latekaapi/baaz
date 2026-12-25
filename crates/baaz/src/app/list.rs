//! What a person can do to a row: rename, pin, hide, archive, clear the
//! empty ones, and undo any of it.
//!
//! Every one of these is a local override written to Baaz's own store
//! (`docs/03-composer.md` §5); Muse's storage is read-only, so a name or a
//! hidden flag never reaches the wire.
//!
//! Part of [`Harness`]; see [`crate::app`] for what the entity owns.

use super::*;
use crate::session_list::{ListFacts, SessionList};

/// How sessions leave the list ([`Harness::forget_sessions`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Leave {
    /// Archived or hidden: set aside with a way back, so what Undo and a
    /// reopen need stays.
    PutAway,
    /// Deleted (or a draft that never landed): nothing is kept.
    Delete,
}

impl Harness {
    /// Which grouping the sidebar draws ([`SessionList::effective_group_by`]).
    pub(crate) fn effective_group_by(&self, cx: &gpui::App) -> crate::layout::GroupBy {
        SessionList::effective_group_by(cx)
    }

    /// What a list read needs from the root: the open session, the awaited
    /// click, whether either is an unsent draft, and whose agent's terminal
    /// tasks run ([`ListFacts`]). Read live on every call, so a read right
    /// after a switch sees the switch.
    pub(crate) fn list_facts(&self, cx: &gpui::App) -> ListFacts {
        let active = self.active_id(cx);
        let pending = self.open_state.pending_id.clone();
        ListFacts {
            active_unsent: active.as_deref().is_some_and(|id| self.open_state.is_unsent(id)),
            pending_unsent: pending.as_deref().is_some_and(|id| self.open_state.is_unsent(id)),
            active,
            pending,
            tasks: self.terminal_dock.read(cx).host().read(cx).tasks.running_counts(),
            pages: self.session_page_counts(cx),
            using: self.terminal_service.desktop_using(),
            filling: self.right_pane.read(cx).worker.as_ref().filter(|_| crate::layout::Layout::get(cx).right_fills()).map(|(view, _)| view.read(cx).rt(cx).session_id.clone()),
        }
    }

    /// How many pages (tabs of its own) each session owns, in first-seen
    /// order: the rows' "N pages". A blank tab is no page
    /// (after "Close page" the pane's fresh "No page yet"
    /// tab kept "1 page" on the row); a session with only blank tabs is
    /// left out, and so is a session put away. Nothing until the tabs are
    /// loaded.
    pub(crate) fn session_page_counts(&self, cx: &gpui::App) -> Vec<(String, u32)> {
        let browser = self.browser.read(cx);
        if !browser.tabs_loaded {
            return Vec::new();
        }
        browser
            .tabs
            .session_tabs(None)
            .into_iter()
            .filter(|(session, _)| !self.put_away(session, cx))
            .map(|(session, tabs)| (session, tabs.iter().filter(|tab| !crate::browser::tabs::is_blank_url(&tab.url)).count() as u32))
            .filter(|(_, pages)| *pages > 0)
            .collect()
    }

    /// Whether `session` is put away (archived or hidden): its tabs are
    /// kept for Undo and a reopen, and Browse leaves its folder out.
    pub(crate) fn put_away(&self, session: &str, cx: &gpui::App) -> bool {
        self.session_list.read(cx).overrides.get(session).is_some_and(|meta| meta.archived || meta.hidden)
    }

    /// The rows the sidebar should draw ([`SessionList::visible`]) for this
    /// window's facts.
    pub(crate) fn visible_sessions(&self, cx: &gpui::App) -> Rc<Vec<SessionEntry>> {
        self.session_list.read(cx).visible(&self.list_facts(cx), cx)
    }

    #[cfg(feature = "probe")]
    /// The sidebar's grouping ([`SessionList::grouping`]) for this window's facts.
    pub(crate) fn sidebar_grouping(&self, cx: &gpui::App) -> Rc<sidebar::Grouping> {
        self.session_list.read(cx).grouping(&self.list_facts(cx), cx)
    }


    /// Something the list is derived from changed: the list says so
    /// ([`SessionList::invalidate`]) and its observers redraw.
    ///
    /// Called from the places that can change it — the `session/list`
    /// reply, [`Self::rejoin`] (which every override edit and the index read
    /// go through), the three view toggles, and the replay's single row.
    pub(crate) fn invalidate_list(&mut self, cx: &mut gpui::App) {
        self.session_list.update(cx, |list, cx| list.invalidate(cx));
    }


    /// One row changed from `before` ([`SessionList::invalidate_row`]).
    pub(crate) fn invalidate_row(&mut self, before: &SessionEntry, cx: &mut gpui::App) {
        self.session_list.update(cx, |list, cx| list.invalidate_row(before, cx));
    }

    // ---------------------------------------------- session operations (A2)

    /// Change one session's override and write the store.
    ///
    /// The write is synchronous, and deliberately: it is a few hundred bytes,
    /// it happens on a gesture rather than in a loop, and a background write
    /// can lose a rename to a window that closed a moment later — which is the
    /// one outcome a store exists to prevent.
    pub(crate) fn set_override(&mut self, session_id: &str, edit: impl FnOnce(&mut SessionMeta), cx: &mut Context<Self>) {
        let before = self.session_list.read(cx).overrides.get(session_id).cloned();
        self.session_list.update(cx, |list, _| edit(list.overrides.entry(session_id.to_owned()).or_default()));
        self.forget_last_session_if_put_away(cx);
        // An edit that changed nothing — a reopen re-stating the project the
        // session already has — settles nothing: the rejoin and search
        // rebuild it used to run were 75 ms of UI thread on every provider
        // reopen (perf P1, 2026-10-18), for a list and index that could not
        // differ.
        if before.as_ref() == self.session_list.read(cx).overrides.get(session_id) {
            return;
        }
        // A session with no row, no index entry and no chain link is
        // nothing a rejoin or the search index reads: a new session's
        // project lands here before either exists, and the full rejoin and
        // search rebuild cost 0.7–1.2 s of UI thread over ~2,600 rows for
        // a change neither could see. The store is still written.
        let inert = !self.session_list.read(cx).sessions.iter().any(|entry| entry.id == session_id)
            && !self.session_list.read(cx).index.contains_key(session_id)
            && !crate::sidebar::needs_collapse(session_id, &self.session_list.read(cx).overrides);
        if inert {
            crate::sessions::save(&self.session_list.read(cx).overrides);
            cx.notify();
            return;
        }
        // One session's override: its row rejoins and its search row
        // re-syncs, not the whole list (speed S4 — the byline and the
        // generated title land here after every finished turn).
        let ids: std::collections::HashSet<String> = std::iter::once(session_id.to_owned()).collect();
        self.settle_overrides_scoped(Some(&ids), cx);
    }

    /// The same edit applied to a batch of sessions, settled once.
    ///
    /// Hiding forty empty sessions one at a time rejoined the whole list,
    /// rewrote `sessions.json` and rebuilt the search index forty times over
    /// ; the visible result was identical and the work
    /// was quadratic in the batch. The edit still runs per row, because that
    /// is what an override is; everything downstream of it runs once.
    pub(super) fn set_overrides(
        &mut self,
        ids: &[String],
        mut edit: impl FnMut(&mut SessionMeta),
        cx: &mut Context<Self>,
    ) {
        if ids.is_empty() {
            return;
        }
        for session_id in ids {
            self.session_list.update(cx, |list, _| edit(list.overrides.entry(session_id.clone()).or_default()));
        }
        self.forget_last_session_if_put_away(cx);
        self.settle_overrides(cx);
    }

    /// An override edit that archived or hid the session a
    /// relaunch would resume forgets it there.
    fn forget_last_session_if_put_away(&mut self, cx: &mut Context<Self>) {
        let Some(last) = crate::layout::Layout::get(cx).last_session.clone() else { return };
        let put_away = self.session_list.read(cx).overrides.get(&last).is_some_and(|meta| meta.archived || meta.hidden);
        if put_away {
            self.forget_last_session_if(|id| id == last, cx);
        }
    }

    /// What every override edit costs once it is made: the rows rejoin, the
    /// store is written, and the search index is synced around the change.
    /// The snapshot is taken here and written off the UI thread, only the
    /// rows that changed. It replaces any queued pane-state
    /// snapshot, so stale state never lands over this edit, and the quit
    /// flush waits for it ([`crate::sessions::save`]).
    fn settle_overrides(&mut self, cx: &mut Context<Self>) {
        self.settle_overrides_scoped(None, cx);
    }

    /// [`Self::settle_overrides`] for the sessions `only` names (`None`:
    /// every row): the rejoin and the search sync are scoped alike.
    fn settle_overrides_scoped(&mut self, only: Option<&std::collections::HashSet<String>>, cx: &mut Context<Self>) {
        self.rejoin_scoped(only, cx);
        crate::sessions::save(&self.session_list.read(cx).overrides);
        match only {
            Some(ids) => self.rebuild_search_index_for(ids, cx),
            None => self.rebuild_search_index(cx),
        }
        cx.notify();
    }

    /// Write the provider records off the UI thread, and the sessions'
    /// facts beside them (a record's title, first prompt, project and
    /// hand-off links are the same row's facts): the snapshots are taken
    /// here and queued on `baaz.db`'s writer, which writes only the rows
    /// that changed, so a later snapshot always wins and the store can grow
    /// (a record per opened Muse session, docs/70) without costing a frame.
    /// The quit flush waits for it ([`crate::app::flush_stores`]).
    pub(crate) fn persist_provider_sessions(&mut self, cx: &mut Context<Self>) {
        crate::provider_sessions::save(&self.session_list.read(cx).provider_sessions);
        crate::sessions::save(&self.session_list.read(cx).overrides);
    }

    /// Forget `project_id` on every session that carries it, settled once:
    /// project removal re-resolves the rows by root, so a later re-add finds
    /// them again.
    pub(crate) fn clear_session_projects(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .session_list.read(cx).sessions
            .iter()
            .filter(|entry| entry.project.as_deref() == Some(project_id))
            .map(|entry| entry.id.clone())
            .collect();
        self.set_overrides(&ids, |meta| meta.project = None, cx);
    }

    /// `/name`, and the row's inline field: rename the active session.
    pub(crate) fn rename_session(&mut self, session_id: String, name: Option<String>, cx: &mut Context<Self>) {
        let name = name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
        self.set_override(&session_id, |meta| meta.name = name, cx);
        self.overlays.update(cx, |o, cx| {
            o.close(crate::overlay_stack::LayerKind::RenameSession, cx);
        });
    }

    /// The session whose row is being renamed in place (the overlay stack's
    /// `RenameSession` entry).
    pub(crate) fn renaming(&self, cx: &gpui::App) -> Option<String> {
        self.overlays.read(cx).stack.renaming().cloned()
    }

    /// The project being renamed through the header's rename field: the
    /// same `rename` field does it, and `ConfirmRename` commits the project
    /// while this stands rather than the session row.
    pub(crate) fn renaming_project(&self, cx: &gpui::App) -> Option<String> {
        self.overlays.read(cx).stack.renaming_project().cloned()
    }

    /// An inline rename on the overlay stack: Escape drops it and hands
    /// the keyboard to the composer.
    pub(crate) fn rename_entry(layer: crate::overlay_stack::Layer) -> crate::overlay_stack::Entry {
        crate::overlay_stack::Entry::new(layer).on_close(|_, baaz, cx| baaz.arm_composer_focus(cx))
    }

    /// Open the inline field on a row, seeded with what the row says now.
    pub(crate) fn start_rename(&mut self, session_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let current = self
            .session_list.read(cx).overrides
            .get(&session_id)
            .and_then(|m| m.name.clone())
            .or_else(|| self.session_list.read(cx).sessions.iter().find(|e| e.id == session_id).map(|e| e.label.clone()))
            .unwrap_or_default();
        self.rename_input(cx).update(cx, |state, cx| {
            state.set_placeholder("Name this session", window, cx);
            state.set_value(current, window, cx);
            // Typing replaces the old name, as everywhere on the Mac.
            state.select_all(window, cx);
        });
        let entry = Self::rename_entry(crate::overlay_stack::Layer::RenameSession(session_id));
        self.overlays.update(cx, |o, cx| o.push(entry, cx));
        window.focus(&self.rename_input(cx).focus_handle(cx), cx);
    }

    /// Commit whatever is in the rename field: the project when a project
    /// rename is active, else the session row.
    pub(crate) fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming_project(cx).is_some() {
            self.commit_project_rename(cx);
            let _ = window;
            return;
        }
        let Some(session_id) = self.renaming(cx) else { return };
        let text = self.rename_input(cx).read(cx).value().to_string();
        self.rename_session(session_id, Some(text), cx);
        self.arm_composer_focus(cx);
        let _ = window;
    }

    /// Hide a batch of EMPTY sessions with a way back for eight seconds:
    /// one toast, one Undo that restores the whole batch — "Clear empty
    /// sessions" (everything it cleared). Hiding is not a person's concept
    /// any more (Hide folded into Archive, `/hide` archives);
    /// it stays for sessions with no turns because an empty draft is not a
    /// session the person holds either, so there is nothing to archive.
    pub(super) fn hide_batch(&mut self, ids: Vec<String>, title: String, detail: &str, cx: &mut Context<Self>) {
        // Hidden sessions are never cached: a parked view of one is dropped,
        // and reopening (after Undo) pages it afresh.
        self.forget_sessions(&ids, Leave::PutAway, cx);
        self.set_overrides(&ids, |meta| meta.hidden = true, cx);
        self.push_undo(
            UndoBatch::Hidden(ids),
            title,
            detail.to_owned(),
            cx,
        );
    }

    /// The one enumerator for sessions leaving the list: delete,
    /// archive and hide ("Clear empty") all come here, and so does a
    /// provider draft that never landed. Everything the window holds live
    /// for `sessions` goes: the parked views (dropping one hangs its child
    /// up), the session a relaunch resumes, whether a lead stands folded
    /// (kept when it is only put away), the jobs their agents started
    /// in the terminal ([`Self::stop_agent_jobs`]) and their
    /// finished tasks — what still runs (a stopped job winding down, the
    /// person's own) stays listed until it ends — their
    /// message marks, waiting messages and watches
    /// ([`Self::forget_session_messages`]), the views pushed on the right
    /// pane for them and a search pick waiting to land on one,
    /// the tool service's trust, aliases, pages, grants and bridge tokens
    /// (shared children keep their token across Undo, with trust suspended), the
    /// browser's pages and agent tabs for them, the download notes waiting
    /// for them, the terminal's provider note, a draft's names, and the
    /// list's title, byline and folder bookkeeping.
    ///
    /// Then the disk ([`baaz_core::sessions`]): a [`Leave::Delete`] removes
    /// their tabs, their records and rows, and everything Baaz kept for
    /// them, off the UI thread, and offers a transcript in Baaz's own home
    /// for the Trash ([`Self::offer_transcript_trash`]); a
    /// [`Leave::PutAway`] keeps what Undo and a reopen need (rows, tabs,
    /// pictures, checkpoints; the table in the architecture doc's state
    /// section) and removes only
    /// what a running session holds (its MCP configs, its search preview,
    /// its memory mark: back in the list, it is told the project's notes
    /// again). The open view is the caller's: it decides what opens
    /// instead.
    pub(crate) fn forget_sessions(&mut self, sessions: &[String], leave: Leave, cx: &mut Context<Self>) {
        if sessions.is_empty() {
            return;
        }
        let named = |id: &str| sessions.iter().any(|session| session == id);
        let delete = leave == Leave::Delete;
        let kept_tokens: Vec<String> = sessions.iter().filter(|id| {
            if delete { return false; }
            let list = self.session_list.read(cx);
            let provider = self.registry.find_runtime(self.active.as_ref(), id, cx).map(|rt| rt.read(cx).provider_kind())
                .or_else(|| list.provider_sessions.get(*id).and_then(|record| crate::providers::ProviderId::parse_known(&record.provider)))
                .or_else(|| list.sessions.iter().find(|row| row.id == **id).map(|row| row.provider));
            provider.is_some_and(|p| p.has(provider::ProviderTrait::SharedChild))
        }).cloned().collect();
        self.registry.forget_where(named);
        self.remote_forget(sessions, cx);
        self.forget_last_session_if(named, cx);
        let layout = crate::layout::Layout::get(cx);
        if delete && layout.folded_leads.iter().chain(&layout.opened_leads).any(|id| named(id)) {
            crate::layout::Layout::update(cx, |layout| {
                layout.folded_leads.retain(|id| !named(id));
                layout.opened_leads.retain(|id| !named(id));
            });
        }
        self.stop_agent_jobs(sessions, "it left the list", cx);
        self.forget_session_messages(sessions, delete, cx);
        self.right_pane.update(cx, |pane, _| pane.forget_sessions(sessions));
        self.overlays.update(cx, |o, _| {
            if o.pending_find.as_ref().is_some_and(|(id, _)| sessions.contains(id)) {
                o.pending_find = None;
            }
        });
        let host = self.terminal_host(cx);
        host.update(cx, |host, cx| host.forget_tasks(sessions, cx));
        self.terminal_service.forget_sessions(sessions, delete, &kept_tokens);
        if delete {
            self.ensure_tabs_loaded(cx);
        }
        self.forget_browser_sessions(sessions, delete, cx);
        for session in sessions {
            crate::download_notes::forget(session);
            self.terminal_dock.update(cx, |dock, _| dock.forget_provider(session));
            self.open_state.forget_opening(session);
        }
        self.session_list.update(cx, |list, _| list.forget_live(sessions, delete));
        match leave {
            Leave::PutAway => baaz_core::sessions::put_away_sessions(sessions),
            Leave::Delete => self.delete_records(sessions, cx),
        }
    }

    /// [`Self::forget_sessions`]'s delete half: the rows, facts and records
    /// leave the list, and the disk is cleared off the UI thread.
    fn delete_records(&mut self, sessions: &[String], cx: &mut Context<Self>) {
        let leaving: Vec<baaz_core::sessions::Leaving> = sessions
            .iter()
            .map(|id| {
                let record = self.session_list.read(cx).provider_sessions.get(id);
                baaz_core::sessions::Leaving {
                    provider: record.map(|record| record.provider.clone()).unwrap_or_default(),
                    id: id.clone(),
                    imported: record.is_some_and(|record| record.is_imported()),
                    folder: record.and_then(|record| record.workspace.clone()).map(std::path::PathBuf::from),
                }
            })
            .collect();
        let (mut rows, mut facts, mut records) = (false, false, false);
        self.session_list.update(cx, |list, _| {
            for id in sessions {
                let before = list.sessions.len();
                list.sessions.retain(|entry| entry.id != *id);
                rows |= list.sessions.len() != before;
                facts |= list.overrides.remove(id).is_some();
                records |= crate::provider_sessions::remove(&mut list.provider_sessions, id);
            }
        });
        if records {
            self.persist_provider_sessions(cx);
        } else if facts {
            crate::sessions::write(&self.session_list.read(cx).overrides);
        }
        let ids = sessions.to_vec();
        let dir = crate::store::support_dir();
        self.wire_call(cx, move || {
            baaz_browser_core::tabs::forget_from_backup(&dir, &ids);
            baaz_core::sessions::forget_sessions(&leaving)
        }, |this, forgotten, cx| {
            this.session_list.update(cx, |list, _| {
                for (source, message) in forgotten.iter().filter_map(|f| f.branch.as_ref()) {
                    if let Some(counts) = list.branch_counts.get_mut(source) {
                        if let Some(count) = counts.get_mut(message) {
                            *count = count.saturating_sub(1);
                            if *count == 0 { counts.remove(message); }
                        }
                    }
                }
            });
            this.push_branch_counts(cx);
            let transcript: Vec<std::path::PathBuf> = forgotten.into_iter().flat_map(|forgotten| forgotten.transcript).collect();
            this.offer_transcript_trash(transcript, cx);
        });
        if rows || facts || records {
            self.rejoin(cx);
            self.invalidate_list(cx);
        }
    }

    /// Stop the jobs the agents of `sessions` started
    /// in the terminal (the tab owner map, 5.9), saying `why` in the log.
    pub(crate) fn stop_agent_jobs(&mut self, sessions: &[String], why: &str, cx: &mut Context<Self>) {
        let host = self.terminal_host(cx);
        let stopped = host.update(cx, |host, cx| host.stop_agent_jobs(sessions, cx));
        if !stopped.is_empty() {
            crate::baaz_log!("terminal: stopped the agent's jobs in {} for {} ({why})", stopped.join(", "), sessions.join(", "));
        }
    }

    /// One toast with one Undo for one undoable batch, and a timer that takes
    /// both away together, so a press after the toast has gone does nothing.
    pub(crate) fn push_undo(&mut self, batch: UndoBatch, title: String, detail: String, cx: &mut Context<Self>) {
        let toast =
            self.overlays.update(cx, |overlays, cx| overlays.toast_with_action(title, &detail, "Undo", cx));
        let undo = batch.clone();
        self.tasks.push(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_WINDOW).await;
            let _ = this.update(cx, |this, cx| {
                this.overlays.update(cx, |overlays, cx| overlays.dismiss_toast(&toast, cx));
                this.session_list.update(cx, |list, _| list.undo_stack.retain(|batch| *batch != undo));
            });
        }));
        self.session_list.update(cx, |list, _| list.undo_stack.push(batch));
    }

    /// The toast's Undo: put the newest batch back — one "Clear empty"
    /// whole, one archived session, one import, or one undone turn or
    /// reverted file taken back.
    pub(crate) fn undo_newest(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = self.session_list.update(cx, |list, _| list.undo_stack.pop()) else { return };
        match batch {
            UndoBatch::Hidden(ids) => self.set_overrides(&ids, |meta| meta.hidden = false, cx),
            UndoBatch::Archived(ids) => self.unarchive_with_worktrees(ids, cx),
            UndoBatch::Imported(run) => self.undo_import(&run, cx),
            UndoBatch::Files { session_id, n } => self.take_back_undo(&session_id, n, cx),
        }
    }

    /// Pin or unpin a session. Purely local: the list regroups around it
    /// and the store keeps it.
    pub(crate) fn toggle_pin(&mut self, session_id: String, cx: &mut Context<Self>) {
        self.set_override(&session_id, |meta| meta.pinned = !meta.pinned, cx);
    }

    /// Ask before archiving: a danger dialog carrying its target, so only its
    /// own Archive button can confirm it.
    pub(crate) fn open_archive_dialog(&mut self, session_id: String, cx: &mut Context<Self>) {
        let label = self
            .session_list.read(cx).sessions
            .iter()
            .find(|e| e.id == session_id)
            .map(|e| e.label.clone())
            .unwrap_or_else(|| sidebar::UNNAMED.to_owned());
        self.set_dialog(cx, Dialog {
            title: format!("Archive “{label}”?"),
            detail: "Archived sessions stay on disk; Settings › Archived brings them back.".into(),
            kind: DialogKind::Warning,
            primary: "Archive",
            action: DialogAction::Archive,
            archive_target: Some(session_id),
        });
    }

    /// The archive dialog's Archive button, or the `archive-confirm` step.
    pub(crate) fn confirm_archive_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.overlays.read(cx).dialog().and_then(|d| {
            (d.action == DialogAction::Archive).then(|| d.archive_target.clone()).flatten()
        });
        let Some(session_id) = target else { return };
        self.close_dialog(cx);
        self.archive_session(session_id, Some(window), cx);
    }

    /// Archive a session out of the list, with a way back for eight seconds.
    ///
    /// A handoff chain archives as one (`docs/22-handoff.md` §8): the head's
    /// row is the unit the person sees, and every member takes the flag so
    /// none resurfaces past it.
    ///
    /// An archived session is never loaded, so the active one closes when it
    /// is the one archived: the newest remaining visible session opens in its
    /// place, or the empty state when nothing remains.
    ///
    /// A member that runs in one of Baaz's worktrees has it archived too
    /// (work preserved, folder removed, branch kept); while any
    /// such member has a turn running, nothing is archived and a toast says
    /// why; the same while a worker one of them started is at work. The ended tasks the archived sessions led let go of their
    /// worktrees too (5.6; branches kept).
    pub(crate) fn archive_session(&mut self, session_id: String, window: Option<&mut Window>, cx: &mut Context<Self>) {
        // The whole chain, head included: archiving names the head, the
        // expansion covers the members.
        let members = self.chain_members(&session_id, cx);
        // A member in a worktree loses its folder: never from
        // under a running turn. The whole archive waits for it.
        let in_worktrees = self.worktree_members(&members, cx);
        if self.busy_worktree_member(&in_worktrees, cx).is_some() {
            self.overlays.update(cx, |overlays, cx| {
                overlays.toast(
                    "Session is working",
                    "Archiving removes its worktree. Stop it, or let it finish, then archive.",
                    cx,
                )
            });
            return;
        }
        if self.held_by_worker(&members, "archive", cx) {
            return;
        }
        // The open session is archived when it is any member of the chain
        // (the header names the head, the view may be a member).
        let was_active = self.active_id(cx).is_some_and(|id| members.contains(&id));
        // Archived sessions are never cached: a parked view of one is
        // dropped, and reopening (after Undo) pages it afresh.
        self.forget_sessions(&members, Leave::PutAway, cx);
        self.set_overrides(&members, |meta| meta.archived = true, cx);
        if was_active {
            self.active = None;
        }
        // The header and the selection read what is open from the open
        // target first (`open_state.pending_id`, which every landing sets):
        // left on an archived member, the header kept its title after the
        // view was gone.
        if self.open_state.pending_id.as_ref().is_some_and(|id| members.contains(id)) {
            self.open_state.pending_id = None;
        }
        self.archive_worktrees(in_worktrees, cx);
        // A lead's ended tasks keep their worktrees until now.
        self.archive_task_worktrees_of(members.clone(), cx);
        self.push_undo(
            UndoBatch::Archived(members),
            "Session archived".to_owned(),
            "Settings › Archived brings it back.".to_owned(),
            cx,
        );
        // The newest remaining visible session opens in place of the archived
        // one; with no window (a step, not a click) the empty state stays
        // until the person picks a session.
        if was_active {
            if let Some(window) = window {
                let next = self.visible_sessions(cx).first().map(|e| e.id.clone());
                if self.providers.shared_ready() {
                    if let Some(id) = next {
                        self.resume(id, window, cx);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Put a session back in the list (the Archive tray action on an archived
    /// row, or the toast's Undo through [`Self::undo_newest`]). A chain
    /// unarchives as one, symmetric with [`Self::archive_session`]; a
    /// member's archived worktree comes back first.
    pub(crate) fn unarchive_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        let members = self.chain_members(&session_id, cx);
        self.unarchive_with_worktrees(members, cx);
    }

    /// A turn completed in this app: leave the free byline excerpt on the
    /// sidebar row — the user's last request beside the first meaningful
    /// line of the latest reply. Free — the fold is already in memory — so
    /// it refreshes after every completed turn, and skipped when nothing new
    /// arrived, so the store is not rewritten on every completion.
    ///
    /// `view` is the session that finished — often a parked one, never
    /// assumed to be the open one.
    pub(super) fn record_last_summary(&mut self, runtime: &Entity<SessionRuntime>, cx: &mut Context<Self>) {
        let (session_id, summary, ask) = (
            runtime.read(cx).session_id.clone(),
            runtime.read(cx).last_summary_text(),
            runtime.read(cx).last_user_text(),
        );
        if summary.is_none() && ask.is_none() {
            return;
        }
        // The pack turn and its acknowledgement never become the byline:
        // when the newest ask is the destination's pack, the newest
        // summary is its acknowledgement, so neither lands (Y2a). The
        // skip is gated on the destination: any other session's words
        // land untouched, even pack-shaped ones (Y2a3).
        let dest = crate::sidebar::is_handoff_dest(&session_id, &self.session_list.read(cx).overrides);
        let newest_ask_is_pack = dest && ask.as_deref().is_some_and(crate::sidebar::is_pack_text);
        let (summary, ask) = crate::sidebar::byline_landable(summary, ask, newest_ask_is_pack);
        if summary.is_none() && ask.is_none() {
            return;
        }
        let current = self.session_list.read(cx).overrides.get(&session_id);
        if current.and_then(|m| m.last_summary.as_deref()) == summary.as_deref()
            && current.and_then(|m| m.last_ask.as_deref()) == ask.as_deref()
        {
            return;
        }
        self.set_override(&session_id, |meta| {
            if summary.is_some() {
                meta.last_summary = summary;
            }
            if ask.is_some() {
                meta.last_ask = ask;
            }
        }, cx);
    }

    /// Keep one row's live facts current without waiting for `session/list`.
    ///
    /// A started turn reads running with its start (and stands down any
    /// recorded failure — the new turn supersedes it); an approval or
    /// question event re-reads the live view's pending words, which the
    /// wire never carries as text; anything else re-reads the live view's
    /// running bit, so a completed turn stands the row down even before the
    /// list reply lands. The live view is authoritative for its own
    /// attention: once it holds no pending words, stale wire flags clear
    /// rather than pinning the row on `Needs approval` until the next
    /// listing. Side sessions never touch rows — hidden title/byline
    /// workers, not sidebar state. Call after the event reached the view,
    /// so the fold already holds the event's world.
    pub(crate) fn sync_row_live(&mut self, session_id: &str, started: bool, cx: &mut Context<Self>) {
        if self.is_side_session(session_id, cx) {
            return;
        }
        let Some(before) = self.session_list.read(cx).sessions.iter().find(|entry| entry.id == session_id).cloned() else {
            return;
        };
        // The runtime applies its lane's events before the row syncs: when
        // it declined a re-delivered start for a turn it already saw
        // complete, the row declines it too instead of manufacturing a fresh
        // `Working · now`. A session with no runtime keeps the
        // wire's word.
        let settled = started && self.registry.find_runtime(self.active.as_ref(), session_id, cx).is_some_and(|runtime| !runtime.read(cx).working());
        let started_running = started && !settled;
        // The live runtime applies its lane's events before the row syncs:
        // a parked (or view-less) runtime's fold is as current as the
        // open one's, so its row re-reads it the same way (B3b).
        // What it waits for on a page is no card in its transcript, so the
        // row reads it here.
        let on_page = self.terminal_service.page_tools.agent_activity(session_id).and_then(|work| work.asking);
        let on_page = on_page.map(|ask| if ask.approval { "Needs your OK on its page".to_owned() } else { ask.detail });
        let view_truth = self.registry.find_runtime(self.active.as_ref(), session_id, cx).map(|runtime| {
            let runtime = runtime.read(cx);
            let (approval, question) = runtime.row_pending();
            (approval, question.or(on_page), runtime.working())
        });
        let changed = self.session_list.update(cx, |list, _| {
            let Some(entry) = list.sessions.iter_mut().find(|entry| entry.id == session_id) else {
                return false;
            };
            let mut changed = false;
            if started_running {
                let now = crate::clock::now_local();
                if !entry.running {
                    entry.running = true;
                }
                entry.turn_started = Some(now);
                entry.updated = now;
                changed = true;
                if entry.last_error.is_some() {
                    entry.last_error = None;
                    changed = true;
                }
            }
            if let Some((approval, question, running)) = view_truth {
                if entry.approval_command != approval {
                    entry.approval_command = approval;
                    changed = true;
                }
                if entry.pending_question != question {
                    entry.pending_question = question;
                    changed = true;
                }
                if !started && entry.running != running {
                    entry.running = running;
                    changed = true;
                }
                // The view just spoke: no pending words means no pending
                // attention, whatever the last listing said.
                if entry.approval_command.is_none() && entry.pending_question.is_none() && !entry.attention.is_empty() {
                    entry.attention.clear();
                    changed = true;
                }
            }
            changed
        });
        if changed {
            self.invalidate_row(&before, cx);
        }
    }

    /// Lay every live view's truth back over its row: a `session/list`
    /// reply rebuilds rows from the wire's projection, which may still say
    /// idle while a view holds a live turn (a command running after its
    /// approval emits nothing for minutes). Without this the open
    /// session's row flips to `Settled` until its next live event. Runs
    /// with `started: false`, so no row manufactures `Working` — a view
    /// that already stood down stays stood down.
    pub(crate) fn sync_all_live_rows(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.session_list.read(cx).sessions.iter().map(|entry| entry.id.clone()).collect();
        for id in ids {
            if self.find_view(&id, cx).is_some() {
                self.sync_row_live(&id, false, cx);
            }
        }
    }

    /// Record one turn's terminal on its row and in the store: a failed
    /// turn's message is what `Failed` stands on (taken from
    /// `turn/completed`'s `error`, the only place a mid-turn failure
    /// reaches the client — never as a JSON-RPC error), and any other
    /// terminal stands a recorded error down. Only a turn that finished
    /// cleanly while the person was not reading it is unread (the row's
    /// "Finished" dot): a failure says `Failed` instead, and a turn the
    /// person stopped is no news. Side sessions never touch rows. Skipped
    /// when nothing would change, so the store is not rewritten on every
    /// completion.
    pub(crate) fn record_turn_outcome(
        &mut self,
        session_id: &str,
        failed: bool,
        error: Option<&str>,
        stopped: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_side_session(session_id, cx) {
            return;
        }
        let message = error.map(str::trim).filter(|s| !s.is_empty());
        let next = if failed { message.map(str::to_owned) } else { None };
        // The row as the sidebar last drew it: the override write below
        // rejoins from a row already changed here, so it sees no change
        // and leaves the drawn copy stale — the live row of a child lost
        // twice stayed idle while a relaunch drew it `Failed`.
        let before = self.session_list.update(cx, |list, _| {
            list.sessions.iter_mut().find(|entry| entry.id == session_id).map(|entry| {
                let before = entry.clone();
                entry.apply_turn_outcome(failed, error);
                before
            })
        });
        // A clean finish is unread unless the person is reading this
        // session at its end right now; a failure or a stop never is.
        let unread = !failed && !stopped && !self.reading_at_end(session_id, cx);
        let current = self.session_list.read(cx).overrides.get(session_id);
        let current_error = current.and_then(|m| m.last_error.clone());
        let current_unread = current.is_some_and(|m| m.unread);
        if current_error != next || current_unread != unread {
            self.set_override(
                session_id,
                |meta| {
                    meta.last_error = next;
                    meta.unread = unread;
                },
                cx,
            );
        }
        if let Some(before) = before {
            self.invalidate_row(&before, cx);
        }
    }

    /// Whether `session_id` is the open session with its transcript at its
    /// end, and Baaz is the app in front: the only place a finished turn is
    /// read as it lands.
    pub(crate) fn reading_at_end(&self, session_id: &str, cx: &gpui::App) -> bool {
        crate::attention::person_is_here() && self.stands_at_end(session_id, cx)
    }

    /// The person came back to Baaz: the open session, when
    /// it stands at its end, is read now.
    pub(crate) fn read_on_return(&mut self, cx: &mut Context<Self>) {
        if let Some(session_id) = self.active_id(cx).filter(|id| self.stands_at_end(id, cx)) {
            self.mark_read(&session_id, cx);
        }
    }

    fn stands_at_end(&self, session_id: &str, cx: &gpui::App) -> bool {
        self.active.as_ref().is_some_and(|view| {
            let view = view.read(cx);
            view.rt(cx).session_id == session_id && view.at_transcript_end()
        })
    }

    /// The person read `session_id` to its end: its `DoneUnread` clears
    /// , and so does another session's message mark (
    /// 6.2). A no-op for a row that is neither, so the store is not
    /// rewritten on every arrival at the end.
    pub(crate) fn mark_read(&mut self, session_id: &str, cx: &mut Context<Self>) {
        // Another session's message on its row is read too.
        self.session_list.update(cx, |list, cx| list.set_message_mark(session_id, None, cx));
        if self.session_list.read(cx).overrides.get(session_id).is_some_and(|m| m.unread) {
            self.set_override(session_id, |meta| meta.unread = false, cx);
        }
    }

    /// The open session's id. A just-created session has no turns yet
    /// and stays rowless until its first send reveals it; only a real
    /// handoff head keeps its row while still empty.
    pub(crate) fn active_id(&self, cx: &gpui::App) -> Option<String> {
        self.active.as_ref().map(|a| a.read(cx).rt(cx).session_id.clone())
    }


    /// The Sessions view menu's "Group by project": persist the other mode
    /// and regroup. The first toggle is what persists the choice at all —
    /// until then the grouping follows the data.
    pub(crate) fn toggle_group_by(&mut self, cx: &mut Context<Self>) {
        let next = match self.effective_group_by(cx) {
            crate::layout::GroupBy::Project => crate::layout::GroupBy::Date,
            crate::layout::GroupBy::Date => crate::layout::GroupBy::Project,
        };
        crate::layout::Layout::update(cx, |layout| layout.group_by = Some(next));
        self.invalidate_list(cx);
    }

    /// The view menu's Group by submenu: persist `group` and regroup (a
    /// no-op when it already is the grouping).
    pub(crate) fn set_group_by(&mut self, group: crate::layout::GroupBy, cx: &mut Context<Self>) {
        if self.effective_group_by(cx) != group {
            self.toggle_group_by(cx);
        }
    }

    /// The view menu's Sort by submenu: persist the order and regroup.
    pub(crate) fn set_sort_by(&mut self, order: crate::layout::SortBy, cx: &mut Context<Self>) {
        if crate::layout::Layout::get(cx).sort_by == order {
            return;
        }
        crate::layout::Layout::update(cx, |layout| layout.sort_by = order);
        self.invalidate_list(cx);
    }

    /// The view menu's "Clear empty sessions": hide every session with no
    /// turns as one undoable batch, so Undo restores exactly what this hid.
    ///
    /// The open session is excluded here, not by [`SessionEntry::is_empty`]:
    /// `hidden` is a sticky, explicit flag with no auto-clear on activity, so
    /// sweeping a person's live draft would hide it permanently, past its
    /// first send. Provisional rows (turn count unknown) and provider-lane
    /// rows (turns live in the local record) are never swept either.
    pub(crate) fn clear_empty(&mut self, cx: &mut Context<Self>) {
        let active = self.active_id(cx);
        let cleared: Vec<String> = self
            .session_list.read(cx).sessions
            .iter()
            .filter(|entry| {
                !entry.hidden
                    && !entry.archived
                    && !entry.provisional
                    && entry.provider.has(provider::ProviderTrait::NativeSessionList)
                    && entry.is_empty()
                    && !active.as_deref().is_some_and(|id| id == entry.id)
            })
            .map(|entry| entry.id.clone())
            .collect();
        if cleared.is_empty() {
            self.overlays.update(cx, |overlays, cx| overlays.toast("No empty sessions", "Every listed session has at least one turn.", cx));
            return;
        }
        let n = cleared.len();
        self.hide_batch(
            cleared,
            format!("Cleared {n} empty session{}", if n == 1 { "" } else { "s" }),
            "They are still on disk.",
            cx,
        );
    }


    /// Flip a group's disclosure: its id moves in or out of
    /// `closed_groups` and the layout is written. Every group, the unfiled
    /// one included, reads that set the same way.
    pub(crate) fn toggle_group(&mut self, id: String, cx: &mut Context<Self>) {
        crate::layout::Layout::update(cx, |layout| {
            if layout.closed_groups.iter().any(|g| g == &id) {
                layout.closed_groups.retain(|g| g != &id);
            } else {
                layout.closed_groups.push(id);
            }
        });
        self.invalidate_list(cx);
    }

    /// Show a lead's workers or fold them away, and remember it: a fold
    /// holds while they work, an opening once they have settled, and
    /// neither outlives that ([`crate::sidebar::fold_leads`]).
    pub(crate) fn fold_lead(&mut self, id: String, open: bool, cx: &mut Context<Self>) {
        let settled = self.session_list.read(cx).workers_settled(&id, &self.list_facts(cx), cx);
        crate::layout::Layout::update(cx, |layout| {
            for (list, on) in [(&mut layout.folded_leads, !open && !settled), (&mut layout.opened_leads, open && settled)] {
                list.retain(|one| *one != id);
                if on {
                    list.push(id.clone());
                }
            }
        });
        self.invalidate_list(cx);
    }

    /// Stand a project's group open (its id leaves `closed_groups`): a
    /// project just added, or one whose first session starts. `true` when it was closed; the caller regroups.
    pub(crate) fn open_group(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let closed = crate::layout::Layout::get(cx).closed_groups.iter().any(|g| g == id);
        if closed {
            crate::layout::Layout::update(cx, |layout| layout.closed_groups.retain(|g| g != id));
        }
        closed
    }

    /// Flip a project group's "Show N more": its id moves in or out of
    /// `expanded_groups` (persisted exactly like `closed_groups`) and the
    /// list regroups. The group's own disclosure is untouched — an expanded
    /// group can stand closed and open folded.
    pub(crate) fn toggle_expanded(&mut self, id: String, cx: &mut Context<Self>) {
        crate::layout::Layout::update(cx, |layout| {
            if layout.expanded_groups.iter().any(|g| g == &id) {
                layout.expanded_groups.retain(|g| g != &id);
            } else {
                layout.expanded_groups.push(id);
            }
        });
        self.invalidate_list(cx);
    }






    /// F10. A session with no title anywhere: read its head and take the first
    /// `userShell` command as the row's name.
    ///
    /// `session/read` makes no model call, and the answer is cached in the
    /// store, so this costs one read per session, once, ever. It is also
    /// allowed to come back with nothing: the server decides what history it
    /// serves, and a session no host has loaded can serve none. A row that
    /// still has no title after this is honestly [`crate::sidebar::UNNAMED`].
    ///
    /// A stale sidecar (muse 1.2.1, #29473) is "no title this time": one log
    /// line, never a dialog, and the session stays untitled-marked so a later
    /// pass retries once the sidecar has regenerated under a lease.
    pub(super) fn derive_titles(&mut self, cx: &mut Context<Self>) {
        if !self.providers.shared_ready() {
            return;
        }
        let slot = self.providers.clone();
        let wanted: Vec<String> = self
            .session_list.read(cx).sessions
            .iter()
            .filter(|entry| {
                entry.needs_title && !self.session_list.read(cx).titled.contains(&entry.id) && !self.is_side_session(&entry.id, cx)
            })
            .map(|entry| entry.id.clone())
            .take(MAX_TITLE_READS)
            .collect();
        if wanted.is_empty() {
            return;
        }
        self.session_list.update(cx, |list, _| list.titled.extend(wanted.iter().cloned()));
        let work = move || {
            let Ok(lane) = slot.control() else { return Vec::new() };
            wanted
                .into_iter()
                .map(|session_id| {
                    let read = lane.send(provider::Command::ReadSession {
                        session_id: session_id.clone(),
                        metadata_only: false,
                    });
                    match read {
                        Ok(provider::Ack::SessionRead { first_shell_command, .. }) => (
                            session_id,
                            first_shell_command.as_deref().and_then(crate::sessions::shell_title),
                            false,
                        ),
                        Ok(_) => (session_id, None, false),
                        Err(error) => {
                            crate::baaz_log!("session/read for a title failed: {error}");
                            let stale = error.hint() == provider::RefusalHint::StaleHistory;
                            (session_id, None, stale)
                        }
                    }
                })
                .collect::<Vec<_>>()
        };
        self.wire_call(cx, work, |this, derived, cx| {
            for (session_id, title, stale) in derived {
                if stale {
                    this.session_list.update(cx, |list, _| list.titled.remove(&session_id));
                    continue;
                }
                let Some(title) = title else { continue };
                this.set_override(&session_id, |meta| meta.derived_title = Some(title), cx);
            }
        });
    }

    /// F10. A session's transcript may name it when nothing else does:
    /// the first thing the person said, never a command the agent ran. The
    /// first shell command is only the fallback for a session with no user
    /// text at all (a shell-only session).
    ///
    /// Free — the fold is in memory — and the one path that reaches a session
    /// whose history the server will not serve to a `session/read`. The
    /// answer lands in `derived_title`, so the next rejoin keeps the label
    /// a `turn/started` already gave the row (a fresh session reads "New
    /// session" with its reply as the preview until this runs).
    ///
    /// `view` is the session whose transcript speaks — the emitter of the
    /// event, which may be parked.
    pub(super) fn title_from_transcript(&mut self, runtime: &Entity<SessionRuntime>, cx: &mut Context<Self>) {
        let session_id = runtime.read(cx).session_id.clone();
        // A handoff destination keeps the chain title: no rename from the
        // pack or anything after it (Y2a).
        if crate::sidebar::is_handoff_dest(&session_id, &self.session_list.read(cx).overrides) {
            return;
        }
        // The row may not be in the list yet — `session/list` is a round-trip
        // and the transcript is already here — so the question is not "does the
        // row need a title" but "does this session have one".
        let has_title = self.session_list.read(cx).overrides.get(&session_id).is_some_and(|m| m.name.is_some() || m.derived_title.is_some())
            || self.session_list.read(cx).index.get(&session_id).and_then(IndexEntry::label).is_some();
        if has_title {
            return;
        }
        let view = runtime.read(cx);
        // Either form is cut the row's own way: overlong shell commands used
        // to fill the crumb and the row uncut.
        let title = view
            .first_user_title()
            .or_else(|| view.first_shell_title().map(|shell| crate::sidebar::one_line(&shell)));
        let Some(title) = title else { return };
        // Destinations return above, so no pack turn can reach here: only
        // a handoff destination ever has one, and any other session's own
        // words title it, pack-shaped or not (Y2a3).
        self.set_override(&session_id, |meta| meta.derived_title = Some(title), cx);
    }
}
