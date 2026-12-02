//! Full-text search over this workspace's sessions and the files they
//! created: opening the palette, re-querying off the UI thread, and the rows
//! the palette draws.
//!
//! Part of [`Harness`]; see [`crate::app`] for what the entity owns.

use super::*;

// Search syncs started on this thread, and the scoped (one session's rows)
// ones among them, for the B7 and speed S4 tests. Per thread, not per
// process: every gpui test drives its app on its own thread, so a process
// counter let a parallel test's boot rebuild land between one test's reset
// and its assert (a flake seen at Gate 2, 16 Nov).
#[cfg(feature = "probe")]
#[cfg(test)]
thread_local! {
    static SEARCH_REBUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SEARCH_SCOPED_REBUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// One search sync at a time: two overlapping ones fought over the
/// database lock (8 s and 20 s at boot), and the second now finds the
/// first's fingerprint and writes nothing.
static SEARCH_REBUILD: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Harness {
    /// Open the full-text search palette and put the keyboard in its query.
    ///
    /// Reached from the sidebar search icon, Cmd+Shift+F and `/search`; the
    /// empty query lists recent sessions and recently created files, so the
    /// sidebar's quick-filter is still one keypress away.
    pub(crate) fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_palette(PaletteKind::Search, cx);
        self.search_query.update(cx, |state, cx| state.set_value(String::new(), window, cx));
        self.search_sessions.clear();
        self.search_files.clear();
        self.refresh_search(cx);
        window.focus(&self.search_query.focus_handle(cx), cx);
        cx.notify();
    }

    /// The view menu's "Search all projects": flip the scope the next query
    /// reads, persist it, and re-run an open palette.
    pub(crate) fn toggle_search_scope(&mut self, cx: &mut Context<Self>) {
        crate::layout::Layout::update(cx, |layout| layout.search_all_projects = !layout.search_all_projects);
        self.refresh_search(cx);
    }

    /// Re-query the search tables off the UI thread, latest keystroke wins.
    ///
    /// A no-op unless the search palette is open: typing anywhere else must
    /// not touch the disk. When the Sessions view menu narrowed search to the
    /// current project, hits from every other workspace stay out.
    pub(crate) fn refresh_search(&mut self, cx: &mut Context<Self>) {
        if !self.overlays.read(cx).palette().is_some_and(|p| p.kind == PaletteKind::Search) {
            return;
        }
        self.search_epoch += 1;
        let epoch = self.search_epoch;
        let query = self.search_query.read(cx).value().to_string();
        let scope: Option<String> = if crate::layout::Layout::get(cx).search_all_projects {
            None
        } else {
            self.current_project(cx).map(|p| p.root.to_string_lossy().into_owned())
        };
        let work = move || match crate::search::with_reader(|connection| {
            let sessions: Vec<crate::search::SessionHit> =
                crate::search::query_sessions(connection, &query, crate::search::LIMIT)
                    .into_iter()
                    .filter(|hit| crate::search::matches_scope(hit.workspace.as_deref(), scope.as_deref()))
                    .collect();
            let files: Vec<crate::search::FileHit> =
                crate::search::query_files(connection, &query, crate::search::LIMIT)
                    .into_iter()
                    .filter(|hit| crate::search::matches_scope(hit.workspace.as_deref(), scope.as_deref()))
                    .collect();
            (sessions, files)
        }) {
            Ok((sessions, files)) => {
                crate::log::boot_mark(&format!(
                    "search q={query:?} scope={scope:?} sessions={} files={}",
                    sessions.len(),
                    files.len()
                ));
                (sessions, files)
            }
            Err(error) => {
                crate::log::boot_mark(&format!("search db open failed: {error}"));
                (Vec::new(), Vec::new())
            }
        };
        self.wire_call(cx, work, move |this: &mut Self, (sessions, files), cx| {
            if this.search_epoch != epoch {
                return;
            }
            this.search_sessions = sessions;
            this.search_files = files;
            // The selection may point past the new list.
            if let Some(view) = this.palette_view(cx) {
                view.update(cx, |palette, cx| palette.select(0, cx));
            }
            cx.notify();
        });
    }

    /// The session half's rows, one per handoff chain: the label and
    /// project terms the palette shows, every member's transcript text as
    /// the matchable body. Pure over the harness state so tests can pin
    /// the rows without a window; [`Self::rebuild_search_index`] writes
    /// them to the store's search tables (`docs/22-handoff.md` §8.4).
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn search_session_rows(&self, cx: &gpui::App) -> Vec<crate::search::SessionRow> {
        self.search_sync_rows(cx).into_iter().map(|(row, _, _)| row).collect()
    }

    /// [`Self::search_session_rows`] with what [`crate::search::sync_sessions`]
    /// needs beside each row: the sessions whose stored words are the
    /// body (fetched only when the row is written), and a fingerprint of
    /// everything that decides what is written — the row's own words and
    /// each body source's `updated_at_us`. No body text is read or cloned
    /// here: this runs on the UI thread.
    pub(crate) fn search_sync_rows(&self, cx: &gpui::App) -> Vec<(crate::search::SessionRow, Vec<String>, i64)> {
        self.search_rows_scoped(None, cx).unwrap_or_default()
    }

    /// [`Self::search_sync_rows`] for the sessions `only` names (`None`:
    /// all). A scoped build answers `None` when it cannot stand alone —
    /// a named id is in a chain (its row is the head's, built from every
    /// member) or in neither store (its row may have to go) — and the
    /// caller rebuilds everything.
    pub(crate) fn search_rows_scoped(
        &self,
        only: Option<&std::collections::HashSet<String>>, cx: &gpui::App) -> Option<Vec<(crate::search::SessionRow, Vec<String>, i64)>> {
        use std::collections::HashMap;
        let wanted = |id: &str| only.is_none_or(|ids| ids.contains(id));
        // One cache over the whole build: each distinct index root is
        // canonicalized once, not once per row.
        let mut canon = crate::projects::CanonicalCache::default();
        // `is_side_session` scans the session list for a side marker; asked
        // per indexed session that was O(n²) — ~7 M id compares and ~30 ms
        // of UI thread per rebuild on 2,600 sessions (perf P1). The marked
        // ids are collected once instead.
        let marked: std::collections::HashSet<&str> = self
            .session_list.read(cx).sessions
            .iter()
            .filter(|entry| entry.side_marker && wanted(&entry.id))
            .map(|entry| entry.id.as_str())
            .collect();
        // docs/90 9.1: an index entry with no row is searchable only when
        // Baaz holds the session (a row Baaz does not hold is marked above).
        let rowed: std::collections::HashSet<&str> =
            self.session_list.read(cx).sessions.iter().filter(|entry| wanted(&entry.id)).map(|entry| entry.id.as_str()).collect();
        let is_side = |id: &str| {
            self.session_list.read(cx).side_sessions.contains(id)
                || self.session_list.read(cx).overrides.get(id).is_some_and(|meta| meta.side_session)
                || marked.contains(id)
        };
        let mut per_session: HashMap<String, crate::search::SessionRow> = HashMap::new();
        let indexed: Vec<(&String, &crate::index::IndexEntry)> = match only {
            Some(ids) => ids.iter().filter_map(|id| self.session_list.read(cx).index.get_key_value(id)).collect(),
            None => self.session_list.read(cx).index.iter().collect(),
        };
        for (session_id, entry) in indexed {
            // Title side sessions never reach the search palette: their
            // only transcript is the title prompt itself. Nor does a
            // session Baaz does not hold (docs/90 9.1): Muse's index lists
            // every client's sessions, and search covers what Baaz shows.
            if is_side(session_id) || (!rowed.contains(session_id.as_str()) && !self.session_list.read(cx).holds(session_id)) {
                continue;
            }
            let meta = self.session_list.read(cx).overrides.get(session_id);
            let name =
                meta.and_then(|m| m.name.as_deref()).map(str::trim).filter(|s| !s.is_empty());
            let derived = meta
                .and_then(|m| m.derived_title.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let label =
                name.or_else(|| entry.label()).or(derived).unwrap_or(crate::sidebar::UNNAMED);
            let workspace = entry.workspace_root.as_deref().map(|root| canon.get(root));
            // The adopted name too, when this root has one: a renamed
            // project is findable by the name on screen as well as by
            // the folder it still lives in.
            // `workspace` is canonical already; the project roots go
            // through the same cache, so the build reads each from disk
            // once rather than once per indexed session.
            let adopted = workspace
                .as_deref()
                .and_then(|root| self.session_list.read(cx).projects.find_by_canonical_root(root, &mut canon))
                .map(|p| p.name.clone());
            per_session.insert(
                session_id.clone(),
                crate::search::SessionRow {
                    session_id: session_id.clone(),
                    label: label.to_owned(),
                    title: entry.title.clone(),
                    first_prompt: entry.first_user_prompt.clone().unwrap_or_default(),
                    body: entry.search_text.clone(),
                    project: crate::search::project_terms(workspace.as_deref(), adopted.as_deref()),
                    workspace,
                },
            );
        }
        // Claude Code and Codex sessions (docs/50 P3): Baaz's own registry
        // names them, and their words come from their stored transcripts
        // ([`crate::provider_search`]) when the row is written. A session
        // both stores know (never expected) keeps its index row.
        // A scoped build looks its ids up; only a full build walks every
        // record (docs/85 10.8).
        let provider_sessions = &self.session_list.read(cx).provider_sessions;
        let records: Vec<(&String, &_)> = match only {
            Some(ids) => ids.iter().filter_map(|id| provider_sessions.get_key_value(id)).collect(),
            None => provider_sessions.iter().collect(),
        };
        for (session_id, record) in records {
            if !wanted(session_id) || per_session.contains_key(session_id) || is_side(session_id) {
                continue;
            }
            let meta = self.session_list.read(cx).overrides.get(session_id);
            let trimmed = |text: Option<&String>| text.map(|t| t.trim()).filter(|t| !t.is_empty()).map(str::to_owned);
            let title = trimmed(meta.and_then(|m| m.provider_title.as_ref())).unwrap_or_default();
            let first_prompt = trimmed(meta.and_then(|m| m.first_prompt.as_ref())).unwrap_or_default();
            // The row's own title, the one the sidebar shows.
            let label = meta
                .and_then(crate::sessions::SessionMeta::title)
                .map(str::to_owned)
                .unwrap_or_else(|| crate::sidebar::UNNAMED.to_owned());
            let workspace = record.workspace.as_deref().map(|root| canon.get(root));
            let adopted = workspace
                .as_deref()
                .and_then(|root| self.session_list.read(cx).projects.find_by_canonical_root(root, &mut canon))
                .map(|p| p.name.clone());
            per_session.insert(
                session_id.clone(),
                crate::search::SessionRow {
                    session_id: session_id.clone(),
                    label,
                    title,
                    first_prompt,
                    body: String::new(),
                    project: crate::search::project_terms(workspace.as_deref(), adopted.as_deref()),
                    workspace,
                },
            );
        }
        // One row per chain: indexed members share the head's row, so a
        // three-member chain is one palette hit under the head id. The
        // head keeps its own label, title and first prompt; every other
        // member's words join the body, so a match in an early member's
        // turns finds the head. Opening already redirects to the head, so
        // nothing changes there.
        // One cached index build serves every head lookup below, never
        // a walk per indexed session (Y2a3).
        let chain_index = match only {
            Some(ids) => {
                // Standing alone: every named id rowed, none in a chain —
                // each is its own singleton head below.
                let alone = self.with_chain_index(cx, |chains| {
                    ids.iter().all(|id| {
                        per_session.contains_key(id) && chains.head(id) == *id && chains.members(id).len() == 1
                    })
                });
                if !alone {
                    return None;
                }
                None
            }
            None => Some(self.chain_index(cx)),
        };
        let head_of = |id: &str| chain_index.as_ref().map_or_else(|| id.to_owned(), |chains| chains.head(id));
        // The sidebar's labels by id: one pass, not a scan of the list per
        // head (2,600 heads × 2,600 rows).
        let labels: HashMap<&str, &String> = self
            .session_list.read(cx).sessions
            .iter()
            .filter(|entry| wanted(&entry.id))
            .map(|entry| (entry.id.as_str(), &entry.label))
            .collect();
        let mut by_head: HashMap<String, Vec<String>> = HashMap::new();
        for id in per_session.keys() {
            let head = head_of(id);
            by_head.entry(head).or_default().push(id.clone());
        }
        let mut heads: Vec<String> = by_head.keys().cloned().collect();
        heads.sort();
        let mut out = Vec::with_capacity(heads.len());
        for head in heads {
            let mut members = by_head.remove(&head).unwrap_or_default();
            members.sort();
            if is_side(&head) {
                // A chained side session stays unfindable, but its members
                // keep their own rows rather than vanishing with it.
                for member in members {
                    if let Some(row) = per_session.remove(&member) {
                        let body_ids = vec![member.clone()];
                        let fingerprint = self.search_fingerprint(&row, &body_ids, cx);
                        out.push((row, body_ids, fingerprint));
                    }
                }
                continue;
            }
            // Every non-head member's words: label, title, first prompt
            // and transcript text alike.
            let mut extra: Vec<String> = Vec::new();
            for member in &members {
                if member == &head {
                    continue;
                }
                if let Some(row) = per_session.get(member) {
                    for text in [&row.label, &row.title, &row.first_prompt, &row.body] {
                        let text = text.trim();
                        if !text.is_empty() {
                            extra.push(text.to_owned());
                        }
                    }
                }
            }
            // The transcript sources, head first when it has a row, then
            // every other member in id order.
            let mut body_ids: Vec<String> = Vec::new();
            if per_session.contains_key(&head) {
                body_ids.push(head.clone());
            }
            for member in &members {
                if member != &head {
                    body_ids.push(member.clone());
                }
            }
            let mut base = match per_session.remove(&head) {
                Some(row) => row,
                // A head neither store knows (its record is gone):
                // scaffold its row from the first member, renamed to the
                // head (its words already joined `extra` above).
                None => {
                    let first = members[0].clone();
                    let mut row =
                        per_session.remove(&first).expect("chain groups derive from rowed ids");
                    row.session_id.clone_from(&head);
                    row
                }
            };
            // The chain's display title: the collapsed sidebar row when
            // the list has one, else the head's own index label (boot
            // orders vary).
            if let Some(label) = labels.get(head.as_str()) {
                base.label.clone_from(label);
            }
            if !extra.is_empty() {
                base.body = if base.body.is_empty() {
                    extra.join("\n")
                } else {
                    format!("{}\n{}", base.body, extra.join("\n"))
                };
            }
            let fingerprint = self.search_fingerprint(&base, &body_ids, cx);
            out.push((base, body_ids, fingerprint));
        }
        Some(out)
    }

    /// A stable hash of what a search row would write: its words and each
    /// body source's last activity. Never 0, which means "always write".
    fn search_fingerprint(&self, row: &crate::search::SessionRow, body_ids: &[String], cx: &gpui::App) -> i64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (&row.session_id, &row.label, &row.title, &row.first_prompt, &row.body, &row.project, &row.workspace)
            .hash(&mut hasher);
        for id in body_ids {
            id.hash(&mut hasher);
            self.session_list.read(cx).index.get(id).and_then(|entry| entry.updated_at_us).hash(&mut hasher);
            // A provider transcript grows with each settled exchange, which
            // moves its record's turn count and stamp. Hashed only when there
            // is a record: a Muse row's fingerprint stays what it was before
            // provider rows existed, so an upgrade rewrites only the new rows
            // (hashing a `None` here rewrote all 2,612 rows once, 23 s).
            if let Some(record) = self.session_list.read(cx).provider_sessions.get(id) {
                (record.turns, record.updated_ms).hash(&mut hasher);
            }
        }
        match hasher.finish() as i64 {
            0 => 1,
            fingerprint => fingerprint,
        }
    }

    /// How many times [`Self::rebuild_search_index`] ran on this thread.
    /// Test builds only: the B7 pane-toggle test resets it, toggles, and
    /// asserts it stays put — right-pane state is not searchable, so a
    /// toggle must never rebuild.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn search_rebuild_count() -> usize {
        SEARCH_REBUILDS.get()
    }

    /// Zero [`Self::search_rebuild_count`]; see above.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn reset_search_rebuild_count() {
        SEARCH_REBUILDS.set(0);
        SEARCH_SCOPED_REBUILDS.set(0);
    }

    /// Scoped (one-session) search syncs since the last reset (tests).
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn search_scoped_rebuild_count() -> usize {
        SEARCH_SCOPED_REBUILDS.get()
    }

    /// Rebuild the session half of the search tables off the UI thread.
    ///
    /// Runs at boot and after each index refresh; the files half is never
    /// touched here, so recorded files survive a rebuild. When the rebuild
    /// lands while the palette is open, the open query runs again against
    /// the fresh index.
    ///
    /// Never runs for right-pane state (open/kind/width, Files
    /// expand/collapse/select, browser navigations): that state is not
    /// searchable, so those paths persist through the cheap debounced write
    /// instead (see [`Self::schedule_overrides_write`]).
    /// The search sync for a few sessions (speed S4): their rows only,
    /// upserted, when they stand alone; anything else falls back to
    /// [`Self::rebuild_search_index`].
    pub(crate) fn rebuild_search_index_for(&mut self, ids: &std::collections::HashSet<String>, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        let Some(rows) = self.search_rows_scoped(Some(ids), cx) else {
            self.rebuild_search_index(cx);
            return;
        };
        #[cfg(feature = "probe")]
        #[cfg(test)]
        {
            SEARCH_REBUILDS.set(SEARCH_REBUILDS.get() + 1);
            SEARCH_SCOPED_REBUILDS.set(SEARCH_SCOPED_REBUILDS.get() + 1);
        }
        let index_path = crate::index::index_path();
        let provider_of = self.search_body_owners(cx);
        let work = move || {
            let _turn = SEARCH_REBUILD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let synced: Vec<crate::search::SyncRow<'_>> = rows
                .iter()
                .map(|(row, body_ids, fingerprint)| crate::search::SyncRow { row, body_ids, fingerprint: *fingerprint })
                .collect();
            let _ = crate::search::with_writer(|connection| {
                crate::search::upsert_sessions(connection, &synced, &|connection, ids| {
                    crate::transcripts::search_words(connection, &index_path, &provider_of, &crate::transcripts::Homes::for_app(), ids)
                })
            });
        };
        self.wire_call(cx, work, |this: &mut Self, (), cx| {
            this.refresh_search(cx);
        });
    }

    pub(crate) fn rebuild_search_index(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "probe")]
        #[cfg(test)]
        SEARCH_REBUILDS.set(SEARCH_REBUILDS.get() + 1);
        let at = std::time::Instant::now();
        let rows = self.search_sync_rows(cx);
        crate::log::boot_mark(&format!("search-rows-built rows={} in={}ms", rows.len(), at.elapsed().as_millis()));
        let index_path = crate::index::index_path();
        let provider_of = self.search_body_owners(cx);
        let work = move || {
            // One rebuild at a time: two overlapping ones fought over the
            // database lock (8 s and 20 s at boot), and the second now finds
            // the first's fingerprint and writes nothing.
            let _turn = SEARCH_REBUILD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let at = std::time::Instant::now();
            let synced: Vec<crate::search::SyncRow<'_>> = rows
                .iter()
                .map(|(row, body_ids, fingerprint)| crate::search::SyncRow {
                    row,
                    body_ids,
                    fingerprint: *fingerprint,
                })
                .collect();
            let Ok(stats) = crate::search::with_writer(|connection| {
                crate::search::sync_sessions(connection, &synced, &|connection, ids| {
                    crate::transcripts::search_words(connection, &index_path, &provider_of, &crate::transcripts::Homes::for_app(), ids)
                })
            }) else {
                return;
            };
            crate::log::boot_mark(&format!(
                "search-sync-done rows={} {stats:?} in={}ms",
                rows.len(),
                at.elapsed().as_millis()
            ));
        };
        self.wire_call(cx, work, |this: &mut Self, (), cx| {
            this.refresh_search(cx);
        });
    }

    /// Which search body ids are provider-lane sessions, and whose: their
    /// words come from their stored transcripts, never from Muse's index.
    pub(crate) fn search_body_owners(&self, cx: &gpui::App) -> std::collections::HashMap<String, String> {
        self.session_list.read(cx).provider_sessions
            .iter()
            .filter(|(id, _)| !self.session_list.read(cx).index.contains_key(*id))
            .map(|(id, record)| (id.clone(), record.provider.clone()))
            .collect()
    }

    /// The words a search pick of `session_id` lands on in its transcript
    /// (docs/90 8.5): the query, or the part of it the hit's snippet holds.
    pub(crate) fn search_hit_words(&self, session_id: &str, cx: &gpui::App) -> String {
        let typed = self.search_query.read(cx).value().to_string();
        let snippet = self.search_sessions.iter().find(|hit| hit.session_id == session_id).map(|hit| hit.snippet.as_str()).unwrap_or_default();
        baaz_core::session_tools::find_words(std::slice::from_ref(&typed), snippet)
    }

    /// The badge a search row wears: its project's display name, or the
    /// folder name when no project holds the session.
    pub(crate) fn badge_of(&self, entry: &crate::sidebar::SessionEntry, cx: &gpui::App) -> Option<String> {
        match entry.project.as_deref().and_then(|id| self.session_list.read(cx).projects.find(id)) {
            Some(project) => Some(project.name.clone()),
            None => entry.workspace.as_deref().map(crate::sidebar::workspace_folder),
        }
    }

    /// The sidebar's sessions by id: one pass, for a draw that looks up
    /// many hits (docs/85 10.8).
    pub(crate) fn sessions_by_id<'a>(&self, cx: &'a gpui::App) -> std::collections::HashMap<&'a str, &'a crate::sidebar::SessionEntry> {
        self.session_list.read(cx).sessions.iter().map(|entry| (entry.id.as_str(), entry)).collect()
    }

    /// The search palette's rows: session hits, then file hits, in the order
    /// the palette draws them so the keyboard and the click agree.
    ///
    /// Each id carries its section (`s:<session>` or `f:<session>:<path>`).
    /// An empty query is recent sessions from the sidebar order plus recently
    /// recorded files.
    pub(crate) fn search_rows(&self, cx: &gpui::App) -> Vec<(SharedString, SharedString, SharedString)> {
        let mut rows = Vec::new();
        if self.search_query.read(cx).value().trim().is_empty() {
            for entry in self.visible_sessions(cx).iter().take(PALETTE_ROWS) {
                rows.push((
                    format!("s:{}", entry.id).into(),
                    entry.label.clone().into(),
                    SharedString::from("recent"),
                ));
            }
        } else {
            for hit in &self.search_sessions {
                let detail =
                    if hit.snippet.is_empty() { SharedString::from("match") } else { hit.snippet.clone().into() };
                rows.push((format!("s:{}", hit.session_id).into(), hit.label.clone().into(), detail));
            }
        }
        let by_id = if self.search_files.is_empty() { Default::default() } else { self.sessions_by_id(cx) };
        for hit in &self.search_files {
            let label = by_id
                .get(hit.session_id.as_str())
                .map(|entry| entry.label.clone())
                .unwrap_or_else(|| "created file".to_owned());
            rows.push((format!("f:{}:{}", hit.session_id, hit.path).into(), hit.path.clone().into(), label.into()));
        }
        rows
    }
}
