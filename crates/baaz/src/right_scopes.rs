//! The Changes screen's scopes (docs/82 6.3): what the list is a diff of.
//!
//! * **All changes** — the working tree against `HEAD` (the default, and the
//!   only scope the commit box, Push and the PR act in). Its "This session"
//!   section is what the agent changed ([`crate::checkpoints::authors`]: what
//!   its calls name, or all of a turn that ran a command);
//!   what else changed since the session began stands under "Also changed",
//!   unticked (docs/90 11.7, 12.6).
//! * **This session** — the session's first pre-turn checkpoint against the
//!   folder as it is now (written as a tree through a temporary index, so
//!   untracked files count).
//! * **Last turn** — the last finished turn's `pre..post`.
//! * **Turn N** — a turn's own `pre..post`, transient: what the
//!   transcript's `+N −M` chip opens.
//!
//! The checkpoints are [`crate::checkpoints`]' refs, read here as a
//! [`CheckpointIndex`] for the open session (its uuid from `baaz.db`, its
//! refs from the repository, numbered and ordered by its transcript). The
//! scope row shows only when that index has a finished turn: a folder
//! without git, a session that has not finished a turn here, or a capture
//! (unless a probe step loads the fixture index) shows today's screen and
//! no control (rule 13). Every read runs in the background; a file's diff
//! is read when its row opens, never the whole list.

use std::path::Path;

#[cfg(feature = "probe")]
use aui::protocol::ChangeKind;
use aui::protocol::FileChange;
use gpui::{Context, SharedString};

use crate::git_ops::DiffKey;
use crate::right_pane::RightPane;

/// What the Changes list is a diff of (see the module doc).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ChangesScope {
    #[default]
    All,
    Session,
    Last,
    /// One turn, by id (the chip's).
    Turn(String),
}

impl ChangesScope {
    /// `all`, `session` or `last` (the probe verb's words).
    #[cfg(feature = "probe")]
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "all" => Some(Self::All),
            "session" => Some(Self::Session),
            "last" => Some(Self::Last),
            _ => None,
        }
    }
}

/// One turn of the open session that has a checkpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IndexedTurn {
    pub turn_id: String,
    /// Its place among the session's agent turns, from 1.
    pub number: usize,
    pub pre: Option<String>,
    pub post: Option<String>,
}

impl IndexedTurn {
    fn ends(&self) -> Option<(String, String)> {
        Some((self.pre.clone()?, self.post.clone()?))
    }
}

/// The open session's checkpoints, in transcript order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CheckpointIndex {
    pub session_id: String,
    pub turns: Vec<IndexedTurn>,
}

impl CheckpointIndex {
    /// The index of `session_id` from its refs (by ref component) and its
    /// agent turns in order: turns with no checkpoint are left out.
    pub(crate) fn from_refs(session_id: &str, order: &[String], refs: &std::collections::HashMap<String, crate::checkpoints::TurnRefs>) -> Self {
        let turns = order
            .iter()
            .enumerate()
            .filter_map(|(i, turn_id)| {
                let found = refs.get(&crate::checkpoints::component(turn_id))?;
                Some(IndexedTurn { turn_id: turn_id.clone(), number: i + 1, pre: found.pre.clone(), post: found.post.clone() })
            })
            .collect();
        Self { session_id: session_id.to_owned(), turns }
    }

    /// The turn `turn_id`, when it has both checkpoints.
    pub(crate) fn finished(&self, turn_id: &str) -> Option<&IndexedTurn> {
        self.turns.iter().find(|turn| turn.turn_id == turn_id && turn.ends().is_some())
    }

    /// The last turn with both checkpoints.
    pub(crate) fn last(&self) -> Option<&IndexedTurn> {
        self.turns.iter().rev().find(|turn| turn.ends().is_some())
    }

    /// Whether the scope row has anything to offer: a finished turn.
    pub(crate) fn offers(&self) -> bool {
        self.last().is_some()
    }

    /// `scope`'s two ends: `(from, Some(to))` between checkpoints, `(from,
    /// None)` to the folder as it is now. `None` for All changes or a scope
    /// this index cannot answer.
    pub(crate) fn ends(&self, scope: &ChangesScope) -> Option<(String, Option<String>)> {
        match scope {
            ChangesScope::All => None,
            ChangesScope::Session => self.turns.iter().find_map(|turn| turn.pre.clone()).map(|pre| (pre, None)),
            ChangesScope::Last => self.last()?.ends().map(|(pre, post)| (pre, Some(post))),
            ChangesScope::Turn(id) => self.finished(id)?.ends().map(|(pre, post)| (pre, Some(post))),
        }
    }

    /// The words the scope row and the list's caption use.
    pub(crate) fn label(&self, scope: &ChangesScope) -> SharedString {
        match scope {
            ChangesScope::All => "All changes".into(),
            ChangesScope::Session => "This session".into(),
            ChangesScope::Last => "Last turn".into(),
            ChangesScope::Turn(id) => match self.turns.iter().find(|turn| &turn.turn_id == id) {
                Some(turn) => format!("Turn {}", turn.number).into(),
                None => "Turn".into(),
            },
        }
    }
}

/// The list a scope other than All changes shows: its ends, its files, and
/// the working tree's generation it was read at (This session follows it).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScopedList {
    pub scope: ChangesScope,
    pub from: String,
    /// A commit, or the tree the folder was written as.
    pub to: String,
    pub files: Vec<FileChange>,
    pub generation: u64,
}

/// The files the open session's first checkpoint differs from the folder in
/// (docs/90 11.7), and who changed them (12.6).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SessionFiles {
    /// The turns it was read from, with the session's id.
    pub index: CheckpointIndex,
    /// The last turn was running.
    pub running: bool,
    pub paths: Vec<String>,
    pub authors: crate::checkpoints::Authors,
    /// The working tree's generation it was read at.
    pub generation: u64,
}

impl SessionFiles {
    /// Read them from the folder as it is now. Blocks on git. `None` when
    /// the session has no checkpoint or git could not be read.
    fn read(dir: &Path, index: CheckpointIndex, calls: &TurnCalls, running: bool, generation: u64, cache: &crate::checkpoints::SpanCache) -> Option<Self> {
        let (from, _) = index.ends(&ChangesScope::Session)?;
        let now = crate::checkpoints::write_tree(dir).ok()?;
        let paths = crate::checkpoints::diff_files(dir, &from, &now)?.into_iter().map(|file| file.path).collect();
        let top = crate::checkpoints::top(dir)?;
        let wrote = |turn: &str| match calls.get(turn) {
            Some(Some(named)) => crate::checkpoints::Wrote::Only(named.iter().filter_map(|path| git_name(&top, dir, path)).collect()),
            _ => crate::checkpoints::Wrote::Anything,
        };
        let turns: Vec<crate::checkpoints::TurnRefs> =
            index.turns.iter().map(|turn| crate::checkpoints::TurnRefs { pre: turn.pre.clone(), post: turn.post.clone(), wrote: wrote(&turn.turn_id), ..Default::default() }).collect();
        let authors = crate::checkpoints::authors(dir, &crate::checkpoints::spans(&turns, &now, running), &now, cache)?;
        Some(Self { index, running, paths, authors, generation })
    }

    /// Whose each file is, with the targets of the session's edit calls: one
    /// is the agent's too (a turn may have no checkpoint), unless its change
    /// was committed or undone since.
    fn own(&self, root: &Path, edits: Vec<String>) -> OwnFiles {
        let wrote = !edits.is_empty() || !self.authors.settled.is_empty() || !self.authors.agent.is_empty();
        let edits = edits.into_iter().filter(|edit| !self.authors.settled.iter().any(|path| crate::right::edit_covers(path, edit.trim(), root)));
        let agent: Vec<String> = self.authors.agent.iter().cloned().chain(edits).collect();
        OwnFiles { agent, also: self.paths.clone(), both: self.authors.person.iter().cloned().collect(), wrote }
    }
}

/// The files each turn's calls name, by turn id; `None` for a turn that ran
/// something that names none ([`crate::transcript::turn_calls`]).
pub(crate) type TurnCalls = std::collections::HashMap<String, Option<Vec<String>>>;

/// `path`, as a call in `dir` names it, as git names it under `top`; `None`
/// outside the repository. A file that is gone is found by its folder.
fn git_name(top: &Path, dir: &Path, path: &str) -> Option<String> {
    let path = dir.join(path.trim());
    let real = path.parent().and_then(|parent| parent.canonicalize().ok()).zip(path.file_name()).map(|(parent, name)| parent.join(name));
    let inside = real.as_deref().and_then(|real| real.strip_prefix(top).ok()).or_else(|| path.strip_prefix(top).ok())?;
    Some(inside.to_string_lossy().into_owned())
}

/// All changes' files by section (docs/90 12.6). A path under `agent` is not
/// also listed under `also` ([`crate::right::changes_sections`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OwnFiles {
    /// What the agent changed: "This session", ticked.
    pub agent: Vec<String>,
    /// What changed since the session began: "Also changed", unticked.
    pub also: Vec<String>,
    /// What was changed outside the agent's turns: one under "This session"
    /// says "your edits too".
    pub both: std::collections::HashSet<String>,
    /// The agent changed files here, though none may be left: committed or
    /// undone since.
    pub wrote: bool,
}

/// What a read of a session's checkpoints needs from it.
#[derive(Clone, Debug)]
pub(crate) struct SessionFacts {
    pub id: String,
    pub provider: String,
    /// Its agent turns, in order.
    pub order: Vec<String>,
    pub calls: TurnCalls,
    pub running: bool,
}

impl SessionFacts {
    pub(crate) fn of(rt: &crate::session::SessionRuntime) -> Self {
        Self { id: rt.session_id.clone(), provider: rt.provider_kind().as_str().to_owned(), order: rt.assistant_turn_ids(), calls: rt.session().map(|s| crate::transcript::turn_calls(&s.turns)).unwrap_or_default(), running: rt.turn_running() }
    }

    /// The session's checkpoints in the repository of `dir`. Blocks.
    fn index(&self, dir: &Path) -> CheckpointIndex {
        let (provider, id) = (self.provider.clone(), self.id.clone());
        let state = crate::store::support_dir();
        let key = crate::db::read(crate::db::path_in(&state), move |db| crate::db::sessions::read_row(&db.conn, &provider, &id).ok().flatten()).flatten();
        let refs = key.and_then(|key| crate::checkpoints::session_refs(dir, &key)).unwrap_or_default();
        CheckpointIndex::from_refs(&self.id, &self.order, &refs)
    }

    /// What the agent changed in `dir` as it is now, for its own commit
    /// (docs/90 12.6): read fresh, whatever the pane shows. Blocks.
    pub(crate) fn own_files(&self, dir: &Path, edits: Vec<String>, cache: &crate::checkpoints::SpanCache) -> OwnFiles {
        match SessionFiles::read(dir, self.index(dir), &self.calls, self.running, 0, cache) {
            Some(read) => read.own(dir, edits),
            None => OwnFiles { agent: edits, ..Default::default() },
        }
    }
}

/// The scope state the Changes screen keeps (in its `ChangesUi`, so it
/// resets with the root).
#[derive(Default)]
pub(crate) struct ScopeState {
    pub scope: ChangesScope,
    pub index: Option<CheckpointIndex>,
    index_reading: bool,
    /// A read was asked for while one ran: read again when it lands.
    index_stale: bool,
    pub scoped: Option<ScopedList>,
    scoped_reading: bool,
    /// All changes' session files, when the session has a checkpoint.
    pub session_files: Option<SessionFiles>,
    session_files_reading: bool,
    /// The turns' raw diffs, read once each.
    pub spans: crate::checkpoints::SpanCache,
    /// The chip's turn and files, waiting on a fresh index.
    chip: Option<(String, Vec<String>)>,
    /// Files the chip opens once the turn's list lands.
    open_when_listed: Option<Vec<String>>,
    /// The open session the pane last drew for (set each frame).
    pub shown_session: Option<String>,
    /// Whether that session can revert a file in this folder now (docs/82
    /// 6.4; set each frame): Changes rows offer "Revert" only then.
    pub revert: bool,
    /// A probe step asked for the fixture index (captures read no refs).
    #[cfg(feature = "probe")]
    pub fixture: bool,
}

impl ScopeState {
    /// The scope row's choices and which is chosen, when it shows: only for
    /// the open session's index, and only when it has a finished turn.
    pub(crate) fn row(&self, session_id: Option<&str>) -> Option<(Vec<SharedString>, Vec<ChangesScope>, usize)> {
        let index = self.index.as_ref().filter(|index| Some(index.session_id.as_str()) == session_id && index.offers())?;
        let mut scopes = vec![ChangesScope::All, ChangesScope::Session, ChangesScope::Last];
        if let ChangesScope::Turn(_) = &self.scope {
            scopes.push(self.scope.clone());
        }
        let active = scopes.iter().position(|scope| scope == &self.scope).unwrap_or(0);
        Some((scopes.iter().map(|scope| index.label(scope)).collect(), scopes, active))
    }

    /// What a row's "Revert" puts back in a scoped list (docs/82 6.4): the
    /// shown turn's id, number and ends in Last turn and Turn N; `None` —
    /// no Revert — in This session (whose ends span turns and the
    /// person's own edits, so "revert" has no one meaning) or while
    /// reverting is not offered.
    pub(crate) fn revert_turn(&self) -> Option<(String, usize, String, String)> {
        if !self.revert {
            return None;
        }
        let index = self.index.as_ref()?;
        let turn = match &self.scope {
            ChangesScope::Last => index.last()?,
            ChangesScope::Turn(id) => index.finished(id)?,
            ChangesScope::All | ChangesScope::Session => return None,
        };
        Some((turn.turn_id.clone(), turn.number, turn.pre.clone()?, turn.post.clone()?))
    }

    /// The open session's files in this folder (docs/90 11.7, 12.6): what
    /// its checkpoints say when they are read — `edits`, the targets of its
    /// Edit and Write calls, miss a shell edit or an MCP tool's, and do not
    /// know the person's — and `edits` alone for a session with none. The
    /// edits count beside the checkpoints too, so a file just written does
    /// not stand under "Other changes" until the next read lands. While the
    /// session's first read is out, it may have written anything: only its
    /// edits are ticked, never every file (F-254).
    pub(crate) fn own_files(&self, session_id: Option<&str>, root: Option<&Path>, edits: Vec<String>) -> OwnFiles {
        match self.session_files.as_ref().filter(|read| Some(read.index.session_id.as_str()) == session_id) {
            Some(read) => read.own(root.unwrap_or(Path::new("")), edits),
            None => OwnFiles { agent: edits, wrote: self.reading_own(), ..Default::default() },
        }
    }

    /// Whether a read of what the session changed is out.
    fn reading_own(&self) -> bool {
        self.index_reading || self.session_files_reading
    }

    /// The shown list's ends when it is not All changes.
    pub(crate) fn scoped_ends(&self) -> Option<(String, String)> {
        self.scoped.as_ref().filter(|list| list.scope == self.scope && self.scope != ChangesScope::All).map(|list| (list.from.clone(), list.to.clone()))
    }
}

/// What a Changes read brought back ([`RightPane::land`]).
pub(crate) enum Landed {
    /// The fixture index (a probe step; a shipped build never builds one).
    #[cfg(feature = "probe")]
    Index(CheckpointIndex),
    /// The background index read.
    IndexRead(CheckpointIndex),
    /// A scope's list (`None`: it could not be read).
    Scoped(ChangesScope, Option<ScopedList>),
    /// All changes' "This session" files (`None`: they could not be read).
    SessionFiles(Option<SessionFiles>),
    /// The scope row's pick.
    Picked(ChangesScope),
    /// A row's diff, read for `key` (`None`: no text diff).
    Diff { path: String, diff: Option<aui::protocol::Diff>, key: DiffKey },
    /// An unchanged run after hunk `hunk` of `path`'s diff, drawn for `key`.
    Gap { path: String, hunk: usize, lines: Vec<String>, key: DiffKey },
}

/// The fixture index a probe step loads: two finished turns.
#[cfg(feature = "probe")]
fn fixture_index(session_id: &str, order: &[String]) -> CheckpointIndex {
    let ids: Vec<String> = if order.len() >= 2 { order[order.len() - 2..].to_vec() } else { vec!["fixture-1".into(), "fixture-2".into()] };
    let turns = ids
        .into_iter()
        .enumerate()
        .map(|(i, turn_id)| IndexedTurn { turn_id, number: i + 1, pre: Some(format!("fixture-pre-{i}")), post: Some(format!("fixture-post-{i}")) })
        .collect();
    CheckpointIndex { session_id: session_id.to_owned(), turns }
}

/// The fixture list for a scope: a slice of the fixture working tree.
#[cfg(feature = "probe")]
fn fixture_files(scope: &ChangesScope, all: &[FileChange]) -> Vec<FileChange> {
    match scope {
        ChangesScope::Session => all.to_vec(),
        ChangesScope::Last => all.iter().filter(|f| f.change != ChangeKind::Deleted).take(2).cloned().collect(),
        _ => all.iter().take(1).cloned().collect(),
    }
}

impl RightPane {
    fn session_facts(&self, cx: &Context<Self>) -> Option<SessionFacts> {
        let view = self.facts.session.as_ref()?;
        Some(SessionFacts::of(view.read(cx).rt(cx)))
    }

    /// Whether a Changes row offers "Revert" (docs/82 6.4): the open
    /// session can act now ([`crate::session::SessionRuntime::undo_ready`])
    /// and the pane reads that session's own folder.
    pub(crate) fn revert_offered(&self, cx: &Context<Self>) -> bool {
        let (Some(view), Some((root, _))) = (self.facts.session.as_ref(), self.facts.project.as_ref()) else { return false };
        let rt = view.read(cx).rt(cx);
        rt.undo_ready() && Path::new(rt.workspace_path().trim_end_matches('/')) == root.as_path()
    }

    /// The open session's id, if any.
    pub(crate) fn scope_session_id(&self, cx: &Context<Self>) -> Option<String> {
        self.facts.session.as_ref().map(|view| view.read(cx).rt(cx).session_id.clone())
    }

    /// After a snapshot: read the session's index when it is missing,
    /// another session's or stale, and follow the working tree in This
    /// session.
    pub(crate) fn scopes_after_snapshot(&mut self, root: &Path, cx: &mut Context<Self>) {
        let session = self.scope_session_id(cx);
        let generation = self.cache.git_generation;
        let state = &mut self.changes_ui(root).scopes;
        let fresh = state.index.as_ref().is_some_and(|index| Some(&index.session_id) == session.as_ref());
        if !fresh {
            // Another session (or none): its scope goes back to All changes.
            if state.scope != ChangesScope::All || state.scoped.is_some() {
                state.scope = ChangesScope::All;
                state.scoped = None;
                self.cache.clear_diffs();
            }
            self.read_index(root, cx);
            return;
        }
        let follow = state.scope == ChangesScope::Session && !state.scoped_reading && state.scoped.as_ref().is_none_or(|list| list.generation != generation);
        if follow {
            self.read_scoped(root, cx);
        }
        self.read_session_files(root, cx);
    }

    /// Read All changes' session files in the background when the session
    /// has a checkpoint and they are missing or older than the tree, the
    /// checkpoints or the turn's end (docs/90 11.7, 12.6). Nothing in the other scopes, which do not draw them.
    fn read_session_files(&mut self, root: &Path, cx: &mut Context<Self>) {
        if crate::runtime::captures() {
            return;
        }
        let generation = self.cache.git_generation;
        let running = self.facts.session.as_ref().is_some_and(|view| view.read(cx).rt(cx).turn_running());
        let session = self.facts.session.clone();
        let state = &mut self.changes_ui(root).scopes;
        if state.scope != ChangesScope::All || state.session_files_reading {
            return;
        }
        let Some(index) = state.index.clone().filter(|index| index.ends(&ChangesScope::Session).is_some()) else { return };
        if state.session_files.as_ref().is_some_and(|read| read.index == index && read.running == running && read.generation == generation) {
            return;
        }
        state.session_files_reading = true;
        let cache = state.spans.clone();
        let calls = session.and_then(|view| view.read(cx).rt(cx).session().map(|s| crate::transcript::turn_calls(&s.turns))).unwrap_or_default();
        let root_buf = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let dir = root_buf.clone();
            let read = cx
                .background_executor()
                .spawn(async move { SessionFiles::read(&dir, index, &calls, running, generation, &cache) })
                .await;
            let _ = this.update(cx, |this: &mut Self, cx| this.land(&root_buf, Landed::SessionFiles(read), cx));
        })
        .detach();
    }

    /// A turn's checkpoint landed for `session_id`: the index is read again
    /// when that session is the one shown.
    pub(crate) fn note_checkpoints(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if self.scope_session_id(cx).as_deref() != Some(session_id) {
            return;
        }
        let Some((root, _)) = self.facts.project.clone() else { return };
        self.read_index(&root, cx);
    }

    /// Read the open session's index in the background (once at a time; a
    /// read asked for meanwhile follows the one running).
    fn read_index(&mut self, root: &Path, cx: &mut Context<Self>) {
        let facts = self.session_facts(cx);
        let state = &mut self.changes_ui(root).scopes;
        if state.index_reading {
            state.index_stale = true;
            return;
        }
        let Some(facts) = facts else {
            state.index = None;
            return;
        };
        #[cfg(feature = "probe")]
        if state.fixture {
            let index = fixture_index(&facts.id, &facts.order);
            self.land(root, Landed::Index(index), cx);
            return;
        }
        if crate::runtime::captures() {
            return;
        }
        state.index_reading = true;
        state.index_stale = false;
        let root_buf = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let dir = root_buf.clone();
            let index = cx
                .background_executor()
                .spawn(async move { facts.index(&dir) })
                .await;
            let _ = this.update(cx, |this: &mut Self, cx| this.land(&root_buf, Landed::IndexRead(index), cx));
        })
        .detach();
    }

    /// A fresh index: keep the scope while it still answers, settle a
    /// waiting chip, and re-read the shown list when its ends moved.
    fn index_landed(&mut self, root: &Path, index: CheckpointIndex, cx: &mut Context<Self>) {
        let current = self.scope_session_id(cx);
        if current.as_deref() != Some(index.session_id.as_str()) {
            // The session moved on while this was read.
            self.changes_ui(root).scopes.index = None;
            return;
        }
        let state = &mut self.changes_ui(root).scopes;
        let chip = state.chip.take();
        state.index = Some(index);
        if let Some((turn_id, files)) = chip {
            let has = state.index.as_ref().is_some_and(|index| index.finished(&turn_id).is_some());
            if has {
                state.open_when_listed = Some(files);
                self.switch_scope(root, ChangesScope::Turn(turn_id), cx);
            } else {
                // No checkpoint for that turn (an old session, no git):
                // the chip does what it always did.
                self.switch_scope(root, ChangesScope::All, cx);
                self.open_turn_files(root, &files, cx);
            }
            return;
        }
        let state = &self.changes_ui(root).scopes;
        let answers = state.index.as_ref().is_some_and(|index| index.ends(&state.scope).is_some());
        if state.scope != ChangesScope::All && !answers {
            self.switch_scope(root, ChangesScope::All, cx);
            return;
        }
        self.read_session_files(root, cx);
        let state = &self.changes_ui(root).scopes;
        let moved = match (state.index.as_ref().and_then(|index| index.ends(&state.scope)), state.scoped.as_ref()) {
            (Some((from, Some(to))), Some(list)) => list.from != from || list.to != to,
            (Some((from, None)), Some(list)) => list.from != from,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if moved {
            self.read_scoped(root, cx);
        }
        self.draft_for_ticks(root, cx);
    }

    /// Show `scope`: the open rows' diffs go (they were another diff's),
    /// and its list is read.
    fn switch_scope(&mut self, root: &Path, scope: ChangesScope, cx: &mut Context<Self>) {
        let state = &mut self.changes_ui(root).scopes;
        if state.scope != scope {
            state.scope = scope;
            state.scoped = None;
            self.cache.clear_diffs();
            self.cache.changes_expanded.remove(root);
        }
        if self.changes_ui(root).scopes.scope != ChangesScope::All {
            self.read_scoped(root, cx);
        }
        self.read_session_files(root, cx);
        self.changes_ui(root).scroll.set_offset(gpui::Point::default());
    }

    /// The scope row's pick (and the probe verb's): `Err` when the row is
    /// not shown or the index cannot answer `scope`.
    pub(crate) fn set_scope(&mut self, root: &Path, scope: ChangesScope, cx: &mut Context<Self>) -> Result<(), String> {
        let session = self.scope_session_id(cx);
        let state = &self.changes_ui(root).scopes;
        if state.row(session.as_deref()).is_none() {
            return Err("no finished turn with checkpoints in this session: the scope row is not shown".into());
        }
        if scope != ChangesScope::All && state.index.as_ref().and_then(|index| index.ends(&scope)).is_none() {
            return Err(format!("no checkpoints answer {scope:?}"));
        }
        self.land(root, Landed::Picked(scope), cx);
        Ok(())
    }

    /// Read the shown scope's list in the background.
    fn read_scoped(&mut self, root: &Path, cx: &mut Context<Self>) {
        let generation = self.cache.git_generation;
        let state = &mut self.changes_ui(root).scopes;
        let scope = state.scope.clone();
        let Some((from, to)) = state.index.as_ref().and_then(|index| index.ends(&scope)) else { return };
        #[cfg(feature = "probe")]
        if state.fixture {
            let all = self.cache.git_for(root).flatten().map(|tree| tree.files).unwrap_or_default();
            let list = ScopedList { files: fixture_files(&scope, &all), scope: scope.clone(), from, to: to.unwrap_or_else(|| "fixture-tree".into()), generation };
            self.land(root, Landed::Scoped(scope, Some(list)), cx);
            return;
        }
        state.scoped_reading = true;
        let root_buf = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let dir = root_buf.clone();
            let read_scope = scope.clone();
            let list = cx
                .background_executor()
                .spawn(async move {
                    let to = match to {
                        Some(to) => to,
                        None => crate::checkpoints::write_tree(&dir).ok()?,
                    };
                    let files = crate::checkpoints::diff_files(&dir, &from, &to)?;
                    Some(ScopedList { scope: read_scope, from, to, files, generation })
                })
                .await;
            let _ = this.update(cx, |this: &mut Self, cx| this.land(&root_buf, Landed::Scoped(scope, list), cx));
        })
        .detach();
    }

    fn scoped_landed(&mut self, root: &Path, list: ScopedList, cx: &mut Context<Self>) {
        let state = &mut self.changes_ui(root).scopes;
        let moved = state.scoped.as_ref().is_none_or(|old| old.from != list.from || old.to != list.to);
        state.scoped = Some(list);
        let open = state.open_when_listed.take();
        if moved {
            self.reload_open_diffs(root, cx);
        }
        if let Some(files) = open {
            self.open_turn_files(root, &files, cx);
        }
    }

    /// Everything a Changes read brings back lands here, and the screen
    /// redraws once: the index, a scope's list, a pick, a row's diff, an
    /// unchanged run.
    pub(crate) fn land(&mut self, root: &Path, landed: Landed, cx: &mut Context<Self>) {
        match landed {
            #[cfg(feature = "probe")]
            Landed::Index(index) => self.index_landed(root, index, cx),
            Landed::IndexRead(index) => {
                let state = &mut self.changes_ui(root).scopes;
                state.index_reading = false;
                if std::mem::take(&mut state.index_stale) {
                    self.read_index(root, cx);
                } else {
                    self.index_landed(root, index, cx);
                }
            }
            Landed::Scoped(scope, list) => {
                let state = &mut self.changes_ui(root).scopes;
                state.scoped_reading = false;
                match list {
                    Some(list) if list.scope == state.scope => self.scoped_landed(root, list, cx),
                    Some(_) => {}
                    None => crate::baaz_log!("changes: the {scope:?} diff could not be read"),
                }
            }
            Landed::SessionFiles(read) => {
                self.changes_ui(root).scopes.session_files_reading = false;
                match read {
                    Some(read) => {
                        self.changes_ui(root).scopes.session_files = Some(read);
                        // The tree may have moved on while this was read.
                        self.read_session_files(root, cx);
                    }
                    None => crate::baaz_log!("changes: this session's files could not be read"),
                }
                self.draft_for_ticks(root, cx);
            }
            Landed::Picked(scope) => self.switch_scope(root, scope, cx),
            Landed::Diff { path, diff, key } => {
                // Another scope's list, or a read the file has moved past:
                // a newer one is out, or the row is gone.
                let target = crate::right_quote::diff_target(root, &path);
                let commented = self.cache.line_select.comments_on(&target);
                let Some(row) = self.cache.file_diffs.get_mut(&path).filter(|row| row.reading.as_ref() == Some(&key)) else { return };
                if commented {
                    // Read again when the comment is gone.
                    row.reading = None;
                    return;
                }
                let diff = diff.map(std::sync::Arc::new);
                let same = row.drawn.as_ref().is_some_and(|(_, old)| *old == diff);
                *row = crate::right::RowDiff { reading: None, drawn: Some((key, diff)) };
                if !same {
                    // The lines moved: what was opened and selected in them
                    // is another body's.
                    self.cache.gap_lines.retain(|(of, _), _| *of != path);
                    if self.cache.line_select.range_for(&target).is_some() {
                        self.cache.line_select.held = None;
                    }
                }
            }
            Landed::Gap { path, hunk, lines, key } => {
                if self.cache.file_diffs.get(&path).and_then(|row| row.drawn.as_ref()).is_none_or(|(at, _)| *at != key) {
                    return;
                }
                self.cache.gap_lines.insert((path, hunk), std::sync::Arc::new(lines));
            }
        }
        cx.notify();
    }

    /// The transcript's `+N −M` chip: that turn's own diff (Turn N) when
    /// it has checkpoints, else the files in All changes as before. The
    /// index is read fresh first: the turn's refs may have just landed.
    pub(crate) fn open_turn(&mut self, root: &Path, turn_id: &str, files: Vec<String>, cx: &mut Context<Self>) {
        let live = self.changes_ui(root).scopes.fixture_on() || !crate::runtime::captures();
        if self.facts.session.is_none() || !live {
            self.open_turn_files(root, &files, cx);
            return;
        }
        self.changes_ui(root).scopes.chip = Some((turn_id.to_owned(), files));
        self.read_index(root, cx);
    }

    /// The row the shown list has at `path`: the working tree's in All
    /// changes — or with no scope row, which the list then is whatever the
    /// scope says (a session with no checkpoints yet) — the scope's list
    /// otherwise. Reads the list the way the render does.
    pub(crate) fn shown_change(&mut self, root: &Path, path: &str) -> Option<FileChange> {
        let scopes = &self.changes_ui(root).scopes;
        if scopes.scope == ChangesScope::All || scopes.row(scopes.shown_session.as_deref()).is_none() {
            return self.cache.git_for(root).flatten().and_then(|tree| tree.change(path).cloned());
        }
        self.changes_ui(root).scopes.scoped.as_ref().and_then(|list| list.files.iter().find(|f| f.path == path).cloned())
    }
}

impl RightPane {
    /// `changes-scope:`'s pane half: in a capture the fixture index stands
    /// in for refs (a capture never writes or reads them); then the pick,
    /// with [`Self::set_scope`]'s refusals.
    #[cfg(feature = "probe")]
    pub(crate) fn step_scope(&mut self, root: &Path, scope: ChangesScope, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if crate::runtime::captures() {
            if self.cache.git_for(root).is_none() {
                self.refresh_now(cx);
            }
            if !self.changes_ui(root).scopes.fixture {
                self.changes_ui(root).scopes.fixture = true;
                self.read_index(root, cx);
            }
        }
        self.set_scope(root, scope, cx)
    }
}

impl RightPane {
    /// `pane_show`'s Changes half (docs/85 13.1): the list on `scope` with
    /// `files` opened. All opens the rows at once; a scoped list opens them
    /// when it lands. `Err` when the index cannot answer the scope (the
    /// scope row's own refusals).
    pub(crate) fn show_scope(&mut self, root: &Path, scope: ChangesScope, files: Vec<String>, cx: &mut Context<Self>) -> Result<(), String> {
        if scope == ChangesScope::All {
            if self.changes_ui(root).scopes.scope != ChangesScope::All {
                self.switch_scope(root, ChangesScope::All, cx);
            }
            if !files.is_empty() {
                self.open_turn_files(root, &files, cx);
            }
            return Ok(());
        }
        if let ChangesScope::Turn(turn_id) = &scope {
            // The chip's own path: it reads the index first when it has none.
            self.open_turn(root, turn_id, files, cx);
            return Ok(());
        }
        self.set_scope(root, scope, cx)?;
        if !files.is_empty() {
            self.changes_ui(root).scopes.open_when_listed = Some(files);
        }
        Ok(())
    }

    /// The last finished turn the loaded index knows (`pane_show`'s
    /// `last_turn`): its id. `None` before the index is read.
    pub(crate) fn last_indexed_turn(&mut self, root: &Path) -> Option<String> {
        self.changes_ui(root).scopes.index.as_ref().and_then(|index| index.last()).map(|turn| turn.turn_id.clone())
    }

    /// Load the fixture index in a capture (as `changes-scope:` does), so a
    /// scripted `pane_show` on a scope has turns to show. Free outside one.
    #[cfg(feature = "probe")]
    pub(crate) fn fixture_scopes_for_capture(&mut self, root: &Path, cx: &mut Context<Self>) {
        if crate::runtime::captures() && !self.changes_ui(root).scopes.fixture {
            if self.cache.git_for(root).is_none() {
                self.refresh_now(cx);
            }
            self.changes_ui(root).scopes.fixture = true;
            self.read_index(root, cx);
        }
    }
}

impl ScopeState {
    /// Whether a probe step loaded the fixture index.
    fn fixture_on(&self) -> bool {
        #[cfg(feature = "probe")]
        {
            self.fixture
        }
        #[cfg(not(feature = "probe"))]
        {
            false
        }
    }
}


#[cfg(test)]
mod own_files_tests {
    use super::*;

    /// docs/90 12.6: an Edit call makes its file the agent's where a turn has
    /// no checkpoint, and no longer once that change was committed (what
    /// stands there now is the person's).
    #[test]
    fn an_old_edit_call_does_not_claim_a_committed_file() {
        let read = SessionFiles {
            paths: vec!["done.rs".into(), "shell.rs".into(), "src/done.rs".into()],
            authors: crate::checkpoints::Authors { agent: vec!["shell.rs".into()], person: vec!["done.rs".into()], settled: vec!["done.rs".into()] },
            ..Default::default()
        };
        let own = read.own(Path::new("/work"), vec!["/work/done.rs".into(), "/work/src/done.rs".into(), "/work/new.rs".into()]);
        assert_eq!(own.agent, ["shell.rs", "/work/src/done.rs", "/work/new.rs"]);
        assert_eq!(own.also, read.paths);
        assert!(own.both.contains("done.rs"));
        // Nothing read yet: the edit calls alone.
        let none = ScopeState::default().own_files(Some("s"), None, vec!["a.rs".into()]);
        assert_eq!(none, OwnFiles { agent: vec!["a.rs".into()], ..Default::default() });
    }

    /// F-237: in a turn that only edited files the person's own edit is
    /// theirs, whatever way the calls name the agent's; a project below the
    /// top of its repository too.
    #[test]
    fn an_edit_of_the_persons_made_while_the_agent_works_is_theirs() {
        let root = std::env::temp_dir().join(format!("baaz-mine-{}", uuid::Uuid::new_v4().simple()));
        let dir = root.join("app");
        std::fs::create_dir_all(&dir).expect("temp");
        let git = |args: &[&str]| assert!(std::process::Command::new("git").current_dir(&dir).args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).output().expect("git").status.success());
        git(&["init", "-q", root.to_str().expect("utf-8")]);
        for name in ["a.rs", "notes.md"] {
            std::fs::write(dir.join(name), "1").expect("written");
        }
        git(&["add", "-A"]);
        git(&["commit", "-qm", "one"]);
        let snap = || crate::checkpoints::snapshot(&dir, None, "t").expect("git").expect("supported").commit;
        let pre = snap();
        std::fs::write(dir.join("a.rs"), "agent").expect("written");
        std::fs::write(dir.join("notes.md"), "person").expect("written");
        let index = CheckpointIndex { session_id: "s".into(), turns: vec![IndexedTurn { turn_id: "t".into(), number: 1, pre: Some(pre), post: Some(snap()) }] };
        let whose = |calls: Option<Vec<String>>| {
            let read = SessionFiles::read(&dir, index.clone(), &TurnCalls::from([("t".to_owned(), calls)]), false, 0, &Default::default()).expect("read");
            (read.authors.agent.join(" "), read.authors.person.join(" "))
        };
        for name in ["a.rs".to_owned(), dir.join("a.rs").display().to_string()] {
            assert_eq!(whose(Some(vec![name])), ("app/a.rs".into(), "app/notes.md".into()));
        }
        assert_eq!(whose(None), ("app/a.rs app/notes.md".into(), "".into()), "a command may have written either");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// F-254: until what the session changed is known, only its edits are its.
    #[test]
    fn a_read_still_out_ticks_no_file_of_the_persons() {
        let own = |reading| ScopeState { session_files_reading: reading, ..Default::default() }.own_files(Some("s"), None, vec!["a.rs".into()]);
        assert!(own(true).wrote && own(true).agent == ["a.rs"]);
        assert!(!own(false).wrote, "nothing to read: the agent has changed none");
    }
}
