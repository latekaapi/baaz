//! The sessions sidebar's library rows (spec §3.7): [`baaz_core::sidebar`]'s
//! [`SessionEntry`] rows projected onto the aui component library's
//! [`SessionSummary`] rows and [`Grouping`]s — by calendar date, or by
//! project — and the hover card's detail.
//!
//! Everything here is pure: rows in, a [`Grouping`] out. The model (state,
//! words, order, chains, buckets) lives in the core crate and is re-exported
//! here, so `crate::sidebar::…` paths name both halves.

use std::collections::HashMap;

use aui_tokens::AgentState;
pub use aui::nav::Grouping;

use aui::nav::{Byline, DateGroup, ProjectGroup, RowStatus, RowStatusKind, SessionSummary};
use chrono::{DateTime, Local};

pub use baaz_core::sidebar::*;

use crate::layout::Layout;
use crate::projects::Projects;
use crate::providers::ProviderMark as _;

/// The library's mark for a [`SessionState`].
pub trait StateMark {
    /// The library's mark for this state; `DoneUnread` is an idle mark with
    /// the unread flag beside it.
    fn agent_state(self) -> AgentState;
}

impl StateMark for SessionState {
    fn agent_state(self) -> AgentState {
        match self {
            SessionState::Working => AgentState::Running,
            SessionState::NeedsYou(_) => AgentState::Waiting,
            SessionState::Failed => AgentState::Failed,
            SessionState::DoneUnread | SessionState::Idle => AgentState::Idle,
        }
    }
}

/// A [`SessionEntry`] as the library draws it: the trailing mark, the
/// status words, the second line, the hover detail and the row itself.
pub trait SessionRow {
    /// The library's state for the row's trailing slot.
    fn state(&self) -> AgentState;
    /// The row's state verdict, against `now`.
    fn row_status(&self, now: DateTime<Local>) -> RowStatus;
    /// The row's second line, when one wins the slot.
    fn second_line(&self) -> Option<Byline>;
    /// The hover detail's content.
    fn detail_data(&self, now: DateTime<Local>) -> aui::nav::SessionDetailData;
    /// The library row for this session, labelled against `now`.
    fn summary(&self, now: DateTime<Local>) -> SessionSummary;
}

impl SessionRow for SessionEntry {
    /// The library's state for the row's trailing slot, from
    /// [`Self::session_state`]: spinner, amber dot, danger dot, the unread
    /// dot (`Idle` + [`SessionSummary::unread`]) or nothing. The one-line
    /// row has no status line and no leading glyph, so this
    /// slot is the only place the state reads.
    fn state(&self) -> AgentState {
        self.session_state().agent_state()
    }

    /// The row's state verdict, against `now`: which sentence names it and
    /// in which colour. The one-line row draws no status line
    /// of its own — the state rides the trailing slot (and the hover card),
    /// and the sentence is the summary line's when Settings turns it on.
    /// The words for [`Self::session_state`], so they always agree with the
    /// mark: `Needs approval`, the question, `Working` with its own
    /// elapsed, `Failed` with the session's elapsed (`Failed · 1h` — the
    /// message itself lives in the hover detail, where it fits), else
    /// `Settled` with elapsed and turn count, or never replied.
    fn row_status(&self, now: DateTime<Local>) -> RowStatus {
        match self.session_state() {
            SessionState::NeedsYou(NeedKind::Approval) => RowStatus::new(RowStatusKind::NeedsApproval, ""),
            SessionState::NeedsYou(NeedKind::Question) => {
                RowStatus::new(RowStatusKind::Asked, self.question_text().unwrap_or_default())
            }
            SessionState::Working => {
                let start = self.turn_started.unwrap_or(self.updated);
                // docs/99 cu: the app its agent is driving, named.
                match self.using_app.as_deref() {
                    Some(app) => RowStatus::new(RowStatusKind::Working, format!("using {app} · {}", elapsed_at(start, now))),
                    None => RowStatus::new(RowStatusKind::Working, elapsed_at(start, now)),
                }
            }
            SessionState::Failed => RowStatus::new(RowStatusKind::Failed, elapsed_at(self.updated, now)),
            SessionState::DoneUnread | SessionState::Idle if self.turns > 0 => {
                let elapsed = elapsed_at(self.updated, now);
                let detail = format!("{elapsed} · {} turn{}", self.turns, if self.turns == 1 { "" } else { "s" });
                RowStatus::new(RowStatusKind::Settled, detail)
            }
            SessionState::DoneUnread | SessionState::Idle => RowStatus::new(RowStatusKind::NoReply, ""),
        }
    }

    /// The row's second line, option B's context: the approval command or
    /// pending question when one exists, else the ask/result byline, else a
    /// one-line preview, else nothing. The `Working…` and `No reply yet`
    /// placeholders retired with the status line, which owns those words
    /// now; `Naming this session…` stays, for a session with nothing else
    /// to say while its generated title is in flight.
    ///
    /// `Some` is an explicit [`Byline`] that wins the slot; `None` falls
    /// through to `project · branch` (via `repo`/`branch`), the Archived
    /// tag, or the library's empty-space line — which keeps its height as
    /// blank space, so a brand-new session is exactly as tall as its
    /// neighbours.
    fn second_line(&self) -> Option<Byline> {
        if self.title_pending {
            return Some(Byline::Placeholder(PLACEHOLDER_NAMING.into()));
        }
        if let Some(ask) = self.last_ask.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(Byline::TwoLines { ask: ask.to_owned().into(), result: self.description.clone().into() });
        }
        if !self.description.trim().is_empty() {
            return Some(Byline::Preview(self.description.clone().into()));
        }
        None
    }

    /// The hover detail's content: the whole picture the row truncates —
    /// full title (capped at [`hover_title`]'s 160-char budget), ask (or
    /// another session's unread message, docs/90 6.2) and latest reply,
    /// the status with its detail (the pending question, the approval command, the terminal error),
    /// project, branch, turn count, last change, workspace path and the
    /// open session's pending words. Only what the app knows: empty words
    /// stay unset and never draw. The `Failed` status carries the terminal
    /// error where it fits; every other state reuses the row's own status
    /// words.
    fn detail_data(&self, now: DateTime<Local>) -> aui::nav::SessionDetailData {
        let status = self.row_status(now);
        let status = if status.kind == RowStatusKind::Failed {
            RowStatus::new(
                RowStatusKind::Failed,
                self.last_error.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or_default(),
            )
        } else if status.kind == RowStatusKind::NeedsApproval {
            RowStatus::new(RowStatusKind::NeedsApproval, self.approval_text().unwrap_or_default())
        } else {
            status
        };
        let elapsed = elapsed_at(self.updated, now);
        aui::nav::SessionDetailData {
            title: Some(hover_title(&self.label).into()),
            // Another session's unread message is the last thing this one
            // was asked (docs/90 6.2): the card says it in place of the ask.
            ask: self.message.as_deref().or(self.last_ask.as_deref()).map(str::trim).filter(|s| !s.is_empty()).map(|s| s.to_owned().into()),
            reply: (!self.description.trim().is_empty()).then(|| self.description.clone().into()),
            status: Some(status),
            project: self.project_name.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.to_owned().into()),
            branch: branch_with_pr(self).map(Into::into),
            turns: Some(usize::try_from(self.turns).unwrap_or(usize::MAX)),
            updated: Some(if elapsed == "now" { "now".into() } else { format!("{elapsed} ago").into() }),
            workspace: self.workspace.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.to_owned().into()),
            pending_question: self.question_text().map(|s| s.to_owned().into()),
            pending_approval: self.approval_text().map(|s| s.to_owned().into()),
        }
    }

    /// The library row for this session, labelled against `now`. Every
    /// row's data carries its provider's mark; the flat
    /// sidebar row does not draw it — only the library's
    /// compact row shows marks, in its meta line.
    fn summary(&self, now: DateTime<Local>) -> SessionSummary {
        let branch = branch_with_pr(self);
        let mut row = SessionSummary::new(self.id.clone(), self.label.clone(), self.state(), elapsed_at(self.updated, now))
            .provider(self.provider.row_mark());
        // Option B's context priority: the live approval/question override
        // first, then the ladder below.
        if let Some(command) = self.approval_text() {
            row = row.attention(command.to_owned());
        } else if let Some(question) = self.question_text() {
            row = row.attention(question.to_owned());
        } else if let Some(message) = self.message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            // docs/90 6.2: another session's message the person has not
            // read yet, ahead of the byline.
            row = row.attention(message.to_owned());
        } else {
            match self.second_line() {
                Some(Byline::Placeholder(text)) => {
                    row = row.placeholder(text);
                }
                Some(Byline::Preview(text)) => {
                    row = row.preview(text);
                }
                Some(Byline::TwoLines { ask, result }) => {
                    row = row.byline(ask, result);
                }
                // No byline and no preview: `project · branch` where either
                // half exists, the Archived tag on a bare archived row, else
                // the library's empty space — one line in every case (the
                // empty line keeps its height as blank space, measured
                // pixel-identical against text lines in the row-B captures).
                None => {
                    if let Some(project) = self.project_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        row = row.repo(project.to_owned());
                    }
                    if let Some(branch) = branch.as_deref() {
                        row = row.branch(branch.to_owned());
                    }
                    if self.archived {
                        row = row.meta(aui::nav::MetaItem::Tag("Archived".into()));
                    }
                }
            }
        }
        // A worktree session carries its branch whatever the second line
        // says: the summary line falls back to it when the session has said
        // nothing newer, and the hover card always shows it.
        if let Some(branch) = branch.as_deref().filter(|_| worktree_branch(self).is_some()) {
            row = row.branch(branch.to_owned());
        }
        // Commands the session's agent started that still run: the row's trailing slot says "N commands".
        row = row.running_tasks(self.tasks_running);
        // The pages the session owns: "N pages" in an empty
        // slot, and beside the `⋯` on hover.
        row = row.pages(self.pages);
        // A provisional row carries no turn count, no running bit and no
        // status verdict — the index knows none of them — so no status is
        // set: the row says no verdict (never a false `Settled · 0
        // turns`), and the real row fills the verdict in when
        // it lands. No layout jump either way: a row is one height
        // in every state.
        if !self.provisional {
            let status = self.row_status(now);
            row = row.status(status.kind, status.detail);
        }
        if self.pinned {
            row = row.pinned();
        }
        if self.running {
            row = row.pulse();
        }
        // docs/90 6.9: another session's unread message shows on
        // the default one-line row as the unread dot, where the row has no
        // other state to show; its words stay on the summary line and in
        // the hover card. A watch's "asked to be told" mark is no message.
        let peer_message = self.message.as_deref().is_some_and(|m| m.starts_with(MESSAGE_MARK));
        if self.session_state() == SessionState::DoneUnread || (peer_message && self.state() == AgentState::Idle) {
            row = row.unread();
        }
        row
    }
}

/// An ask as the hover card says it (docs/90 6.9): a message another
/// session, a lead or Baaz sent reads by who sent it ("Message from deploy ·
/// `<first line>`"), never by its frame; the person's own words as they are.
pub(crate) fn ask_line(text: &str) -> String {
    match baaz_core::origin::parse(text) {
        Some((origin, body)) => match baaz_core::origin::first_line(body).as_str() {
            "" => origin.label(),
            line => format!("{} · {line}", origin.label()),
        },
        None => text.to_owned(),
    }
}

/// How a row's mark for another session's message begins (docs/90 6.2):
/// "Message from `<session>` · `<first line>`".
pub(crate) const MESSAGE_MARK: &str = "Message from ";

/// The branch of the worktree `entry` runs in, when it runs in one of
/// Baaz's, from the process cache.
fn worktree_branch(entry: &SessionEntry) -> Option<String> {
    entry.workspace.as_deref().and_then(|folder| baaz_core::worktrees::cached_branch_for_folder(std::path::Path::new(folder)))
}

/// The branch a row names: its worktree's, else the index's derived one.
pub(crate) fn shown_branch(entry: &SessionEntry) -> Option<String> {
    worktree_branch(entry).or_else(|| entry.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
}

/// The branch as a row draws it: led by its pull request
/// (`PR #12 open · fix-checkout`; the PR first so a narrow row
/// truncates the branch, never the state) wherever the row names its
/// branch — the hover card's meta row and the summary line's `project ·
/// branch`. The flat row has no other place for it: no
/// leading glyph, and the trailing slot holds the row's one state.
fn branch_with_pr(entry: &SessionEntry) -> Option<String> {
    let branch = shown_branch(entry)?;
    Some(match &entry.pull_request {
        Some(pr) => format!("{} · {branch}", pr.label()),
        None => branch,
    })
}

/// Group the entries by calendar day, newest first, against an explicit
/// clock, so tests can pin it and the window's cache can hand back the clock
/// it keyed on. [`grouping_now`] is the clock a frame uses.
pub fn grouping_at(entries: &[SessionEntry], now: DateTime<Local>) -> Grouping {
    let mut sorted: Vec<&SessionEntry> = entries.iter().collect();
    sorted.sort_by_key(|e| std::cmp::Reverse(e.updated));
    let mut groups: Vec<DateGroup> = Vec::new();
    for entry in sorted {
        let label = bucket(entry.updated, now);
        match groups.last_mut() {
            Some(group) if group.label == label => group.sessions.push(entry.summary(now)),
            _ => groups.push(DateGroup::new(label, vec![entry.summary(now)])),
        }
    }
    Grouping::Date(groups)
}

/// Group the entries by project, against an explicit clock.
///
/// One group per adoption in [`Projects::sorted`] order — pinned first, then
/// name, never recency — each a plain muted label with
/// the visible-session count (an empty project still gets its row, counting
/// `"0"`), a running dot when any of its sessions runs, the current-project
/// accent mark on the open session's project (from `current(true)` alone —
/// no layout flag gates it), and, only when its layout flag asks, the
/// trailing branch. Sessions inside run
/// newest-first with pinned rows first, each drawn exactly as the date view
/// draws it. Entries that resolve to no project land in a last muted "Other
/// workspaces" group, each row tagged with its workspace's folder name. A
/// group stands open unless its id is in `closed` — except "Other
/// workspaces", which reads the same set inverted and starts closed, so one
/// flip rule serves both.
///
/// `entries` arrive already filtered: the empty/hidden/archived filters hide
/// rows, never groups.
///
/// A project group shows its pinned rows, then the [`VISIBLE_RECENT`] most
/// recent others; the rest are held back and the group is
/// [folded](aui::nav::ProjectGroup::folded) until its id lands in `expanded`.
/// The open session (`active`) — and the click's target (`pending`) — are
/// always among the visible ones even when older than the fifth: they append
/// past the five rather than displacing a newer row. Unfiled
/// never folds: it is closed until opened and usually short.
pub fn grouping_by_project(
    entries: &[SessionEntry],
    projects: &Projects,
    branches: &HashMap<String, String>,
    view: &GroupView<'_>,
    layout: &Layout,
    now: DateTime<Local>,
) -> Grouping {
    let mut by_project: HashMap<&str, Vec<&SessionEntry>> = HashMap::new();
    let mut other: Vec<&SessionEntry> = Vec::new();
    for entry in entries {
        // A missing root is no project: the row lands in Unfiled
        // even when its stored id still names the adoption.
        match entry.project.as_deref().and_then(|id| projects.find_available(id)) {
            Some(project) => {
                by_project.entry(project.id.as_str()).or_default().push(entry);
            }
            None => other.push(entry),
        }
    }
    // D4: the project the open session belongs to wears the accent mark,
    // drawn from `current(true)` alone (agentic-ui v0.3.15 — the `group_bar`
    // flag no longer gates it). With no session open the store's current
    // project wears it instead — that is the project the header crumb names
    // and the one a new session would land in, so the mark keeps pointing
    // at the same place either way. A brand-new session has no row yet, so
    // its project arrives through `view.active_project` (the caller resolves
    // it past the rows); a session with a row reads its project from the
    // row. Either falls back past a missing root, exactly as the crumb does.
    let current_project: Option<&str> = view
        .active
        .and_then(|open| entries.iter().find(|e| e.id == open))
        .and_then(|e| e.project.as_deref())
        .or(view.active_project)
        .and_then(|id| projects.find_available(id))
        .map(|p| p.id.as_str())
        .or_else(|| projects.effective_current().map(|p| p.id.as_str()));
    let mut groups = Vec::new();
    // Missing roots get no group at all — but stay adopted, so they come
    // back when the path does.
    for project in projects.sorted_available() {
        let mut rows = by_project.remove(project.id.as_str()).unwrap_or_default();
        sort_rows(&mut rows, layout.sort_by);
        // Pinned rows always show and never count toward the five; the open
        // session appends past the cut when it would otherwise be held back.
        // The walk is in group order, so the rescued row keeps its place.
        let mut visible: Vec<&SessionEntry> = Vec::with_capacity(rows.len().min(VISIBLE_RECENT + 1));
        let mut recent = 0usize;
        for entry in &rows {
            if entry.pinned {
                visible.push(entry);
            } else if recent < VISIBLE_RECENT {
                visible.push(entry);
                recent += 1;
            }
        }
        if let Some(open) = view.active {
            if !visible.iter().any(|e| e.id == open) {
                if let Some(entry) = rows.iter().find(|e| e.id == open) {
                    visible.push(entry);
                }
            }
        }
        // The click's target is rescued exactly like the open session: on a
        // client-less run it never becomes the open session, but its row
        // still has to be on screen for the highlight — and the reveal — to
        // mean anything.
        if let Some(pending) = view.pending {
            if !visible.iter().any(|e| e.id == pending) {
                if let Some(entry) = rows.iter().find(|e| e.id == pending) {
                    visible.push(entry);
                }
            }
        }
        let held = rows.len().saturating_sub(visible.len());
        let is_expanded = view.expanded.contains(&project.id);
        let shown: Vec<SessionSummary> = if is_expanded {
            rows.iter().map(|e| e.summary(now)).collect()
        } else {
            visible.into_iter().map(|e| e.summary(now)).collect()
        };
        // A count says how much is inside; at zero it says only that the row
        // is empty, which the absent rows already say, and it puts a
        // meaningless digit on the same baseline as the meaningful ones.
        let count = if rows.is_empty() { String::new() } else { rows.len().to_string() };
        // The plain default group row: no mark; the trailing branch only
        // when its layout flag asks. The label draws its own chevron on
        // hover or while closed, with no switch. The current
        // mark draws from `current(true)` below alone; the retired
        // `group_bar` flag no longer draws a second bar. The count stays.
        let mut group = ProjectGroup::new(project.id.clone(), project.name.clone(), count);
        if layout.group_branch {
            if let Some(branch) = branches.get(&project.id) {
                group = group.trailing(branch.clone());
            }
        }
        // The strongest state of the project's sessions (task 3.2): what
        // its header shows while the group is closed.
        match strongest_state(rows.iter().copied()) {
            Some(SessionState::DoneUnread) => group = group.state(AgentState::Idle).unread(true),
            Some(state) => group = group.state(state.agent_state()),
            None => {}
        }
        if !view.closed.contains(&project.id) {
            group = group.open(shown);
        } else {
            // Closed, the group still hands over its pinned rows, which
            // `lift_pinned` moves to the Pinned section: collapsing a
            // project hid its pins (owner, 10 Dec). The group stays closed
            // and lists nothing once they are lifted.
            group.sessions = rows.iter().filter(|e| e.pinned).map(|e| e.summary(now)).collect();
        }
        if held > 0 {
            group = group.folded(held, is_expanded);
        }
        if current_project == Some(project.id.as_str()) {
            group = group.current(true);
        }
        groups.push(group);
    }
    if !other.is_empty() {
        sort_rows(&mut other, layout.sort_by);
        let sessions: Vec<SessionSummary> = other
            .iter()
            .map(|e| {
                let row = e.summary(now);
                match e.workspace.as_deref().map(workspace_folder) {
                    Some(folder) => row.repo(folder),
                    None => row,
                }
            })
            .collect();
        let count = sessions.len().to_string();
        let mut group = ProjectGroup::new(OTHER_GROUP, UNFILED_LABEL, count).muted();
        // Open unless the person closed it, exactly like a project group.
        // It used to be the one row that read the set inverted, because it
        // held other people's workspaces and started shut; it now holds the
        // default workspace too, so a session started before any project was
        // adopted would otherwise land out of sight.
        if !view.closed.contains(OTHER_GROUP) {
            group = group.open(sessions);
        } else {
            // Its pins still lift, as a closed project's do.
            group.sessions = other.iter().zip(sessions).filter(|(e, _)| e.pinned).map(|(_, row)| row).collect();
        }
        groups.push(group);
    }
    Grouping::Project(groups)
}

/// the rows that will nest under a listed lead, kept out of
/// the grouping (`None` when there are none, so nothing is copied). A
/// worker whose lead is not listed stays a row of its own.
pub fn split_workers<'a>(rows: &'a [SessionEntry], leads: &HashMap<String, String>) -> (Option<Vec<SessionEntry>>, Vec<&'a SessionEntry>) {
    if leads.is_empty() {
        return (None, Vec::new());
    }
    let listed: std::collections::HashSet<&str> = rows.iter().map(|e| e.id.as_str()).collect();
    let is_worker = |e: &SessionEntry| leads.get(e.id.as_str()).is_some_and(|lead| listed.contains(lead.as_str()));
    let workers: Vec<&SessionEntry> = rows.iter().filter(|e| is_worker(e)).collect();
    if workers.is_empty() {
        return (None, workers);
    }
    (Some(rows.iter().filter(|e| !is_worker(e)).cloned().collect()), workers)
}

/// each worker's row moves under its lead's row (`leads`:
/// worker → lead) when the lead is listed; a worker whose lead is not
/// listed stays where it is. One level: a worker's own workers nest under
/// the same lead. `extra` are worker rows kept out of the grouping
/// ([`split_workers`]), attached the same way.
pub fn nest_workers(grouping: Grouping, leads: &HashMap<String, String>, extra: Vec<SessionSummary>) -> Grouping {
    if leads.is_empty() {
        return grouping;
    }
    fn lists(grouping: &mut Grouping) -> Vec<&mut Vec<SessionSummary>> {
        match grouping {
            Grouping::Project(groups) => groups.iter_mut().map(|g| &mut g.sessions).collect(),
            Grouping::Date(groups) => groups.iter_mut().map(|g| &mut g.sessions).collect(),
            Grouping::Status(groups) => groups.iter_mut().map(|g| &mut g.sessions).collect(),
        }
    }
    let mut grouping = grouping;
    let mut listed: std::collections::HashSet<String> = lists(&mut grouping).iter().flat_map(|l| l.iter().map(|s| s.id.to_string())).collect();
    listed.extend(extra.iter().map(|s| s.id.to_string()));
    // The top lead of a chain (a worker's worker nests under the first lead).
    let top = |id: &str| {
        let mut at = id.to_owned();
        for _ in 0..4 {
            match leads.get(&at) {
                Some(lead) if listed.contains(lead) => at = lead.clone(),
                _ => break,
            }
        }
        at
    };
    let mut moved: HashMap<String, Vec<SessionSummary>> = HashMap::new();
    for row in extra {
        let lead = top(&row.id);
        moved.entry(lead).or_default().push(row);
    }
    for list in lists(&mut grouping) {
        let mut kept = Vec::with_capacity(list.len());
        for row in list.drain(..) {
            let lead = top(&row.id);
            if lead != row.id.as_ref() {
                moved.entry(lead).or_default().push(row);
            } else {
                kept.push(row);
            }
        }
        *list = kept;
    }
    for list in lists(&mut grouping) {
        for row in list.iter_mut() {
            if let Some(children) = moved.remove(row.id.as_ref()) {
                row.children.extend(children);
            }
        }
    }
    grouping
}

/// What a lead's task says of a session, beside what the session itself
/// does: a task goes on between its worker's turns, and can need the person
/// with its worker long finished.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskMark {
    /// The task has not ended.
    pub live: bool,
    /// Its worker works on it now, as the Workers block says "working".
    pub working: bool,
    /// What it needs the person for, when it does.
    pub needs: Option<String>,
}

/// Every lead's word on the sessions its tasks name. A session two of them
/// speak of (a worker that delegates in turn) has both words: opening one, a
/// lead of nothing, takes nothing its own lead said.
#[derive(Debug, Default)]
pub struct TaskMarks {
    /// In order, so two leads' words on one session never swap.
    by_lead: std::collections::BTreeMap<String, HashMap<String, TaskMark>>,
    merged: HashMap<String, TaskMark>,
}

impl TaskMarks {
    /// By session, all leads together.
    pub fn all(&self) -> &HashMap<String, TaskMark> {
        &self.merged
    }

    /// What `lead`'s tasks say now, in place of what they said before;
    /// whether that changed anything.
    pub fn set(&mut self, lead: &str, marks: HashMap<String, TaskMark>) -> bool {
        if marks.is_empty() {
            self.by_lead.remove(lead);
        } else {
            self.by_lead.insert(lead.to_owned(), marks);
        }
        self.merge()
    }

    /// `sessions` were deleted: nothing they said, or was said of them, stays.
    pub fn forget(&mut self, sessions: &[String]) {
        self.by_lead.retain(|lead, _| !sessions.contains(lead));
        self.by_lead.values_mut().for_each(|marks| marks.retain(|session, _| !sessions.contains(session)));
        self.merge();
    }

    fn merge(&mut self) -> bool {
        let mut merged: HashMap<String, TaskMark> = HashMap::new();
        for (session, mark) in self.by_lead.values().flatten() {
            let whole = merged.entry(session.clone()).or_default();
            whole.live |= mark.live;
            whole.working |= mark.working;
            whole.needs = whole.needs.take().or_else(|| mark.needs.clone());
        }
        let changed = merged != self.merged;
        self.merged = merged;
        changed
    }
}

/// How the person left the leads' folds ([`crate::layout::Layout`]), and the
/// rows a fold never hides: the open session's, the one being opened, and
/// the worker that fills the window.
pub struct LeadFolds<'a> {
    pub folded: &'a [String],
    pub opened: &'a [String],
    pub keep: [Option<&'a str>; 3],
}

/// Give each lead row its disclosure, and fold away the workers of those
/// that stand folded. A lead whose workers have all settled folds by itself
/// until the person opens it; one with a worker still going stands open
/// until the person folds it. Folded, a worker that needs the person keeps
/// its row, and the lead's says how many work and wait. A worker is a row a
/// task names: a session's branches, and the sessions its agent opened, nest
/// there too and never fold. Also the leads whose workers have all settled:
/// what a press on the chevron means depends on it.
pub fn fold_leads(mut grouping: Grouping, folds: &LeadFolds, tasks: &HashMap<String, TaskMark>) -> (Grouping, Vec<String>) {
    use aui_tokens::AgentState;
    let rows: Vec<&mut SessionSummary> = match &mut grouping {
        Grouping::Project(groups) => groups.iter_mut().flat_map(|g| g.sessions.iter_mut()).collect(),
        Grouping::Date(groups) => groups.iter_mut().flat_map(|g| g.sessions.iter_mut()).collect(),
        Grouping::Status(groups) => groups.iter_mut().flat_map(|g| g.sessions.iter_mut()).collect(),
    };
    let named = |list: &[String], id: &str| list.iter().any(|one| one == id);
    let mut settled_leads = Vec::new();
    for row in rows {
        let worker = |child: &SessionSummary| tasks.contains_key(child.id.as_ref());
        if !row.children.iter().any(worker) {
            continue;
        }
        let waits = |child: &SessionSummary| child.state == AgentState::Waiting;
        // A task's word counts, not its session's turn.
        let works = |child: &SessionSummary| tasks.get(child.id.as_ref()).is_some_and(|task| task.working);
        let needs_you = row.children.iter().filter(|child| worker(child) && waits(child)).count();
        let running = row.children.iter().filter(|child| !waits(child) && works(child)).count();
        let settled = !row.children.iter().any(|child| tasks.get(child.id.as_ref()).is_some_and(|task| task.live || matches!(child.state, AgentState::Running | AgentState::Waiting)));
        if settled {
            settled_leads.push(row.id.to_string());
        }
        let open = if settled { named(folds.opened, &row.id) } else { !named(folds.folded, &row.id) };
        if !open {
            row.children.retain(|child| !worker(child) || waits(child) || folds.keep.contains(&Some(child.id.as_ref())));
        }
        row.fold = Some(aui::nav::LeadFold { open, running, needs_you });
    }
    (grouping, settled_leads)
}

/// Lift the pinned sessions out of a project or date grouping: the v2
/// sidebar draws them in its own Pinned section above the list, so the
/// grouping must not list them a second time (a date grouping left with
/// pinned rows would flatten a second Pinned header). A date bucket left
/// empty by the lift is dropped. Status groupings are untouched. The
/// project's count keeps counting them: the head says how many sessions
/// the project has, not how many rows sit under it.
pub fn lift_pinned(grouping: Grouping) -> (Grouping, Vec<aui::nav::SessionSummary>) {
    match grouping {
        Grouping::Project(mut groups) => {
            let mut pinned = Vec::new();
            for group in &mut groups {
                let (lifted, kept): (Vec<_>, Vec<_>) =
                    std::mem::take(&mut group.sessions).into_iter().partition(|s| s.pinned);
                group.sessions = kept;
                pinned.extend(lifted);
            }
            (Grouping::Project(groups), pinned)
        }
        Grouping::Date(buckets) => {
            let mut pinned = Vec::new();
            let mut kept_buckets = Vec::with_capacity(buckets.len());
            for mut bucket in buckets {
                let (lifted, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut bucket.sessions).into_iter().partition(|s| s.pinned);
                pinned.extend(lifted);
                if !kept.is_empty() {
                    bucket.sessions = kept;
                    kept_buckets.push(bucket);
                }
            }
            (Grouping::Date(kept_buckets), pinned)
        }
        other => (other, Vec::new()),
    }
}

/// The wire id's sidebar mark: the registered provider's own badge;
/// `None` for an id no registered provider answers to.
pub fn provider_mark(id: &str) -> Option<aui_icons::Provider> {
    crate::providers::ProviderId::parse_known(id).map(|provider| provider.row_mark())
}

#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) mod tests;
