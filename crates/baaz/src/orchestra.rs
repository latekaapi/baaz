//! Orchestration, the app half (option B): the lead
//! and worker tools on the bridge, carried out on sessions.
//!
//! A lead session delegates a task to a worker session on any provider; the
//! task is a row in baaz.db ([`baaz_core::tasks`], [`crate::db::tasks`]),
//! its side effects go through the outbox, and the worker's session is an
//! ordinary Baaz session opened in the background
//! ([`Harness::open_worker`]): the person is never moved to it.
//!
//! * The caller is the bridge's session: a lead is whoever calls
//!   `delegate`; a worker is the session a task row names.
//! * Every refusal carries a typed code ([`baaz_core::tasks::Code`]).
//! * The database is read and written off the UI thread; this module hops
//!   back to it to touch sessions.

use mcp_bridge::names;
use std::collections::HashMap;

use baaz_core::tasks::{self as core, Asked, Budget, Code, Criterion, Effect, Proof, Question, Refusal, Role, Status, Task};
use gpui::{AppContext as _, Context};
use serde_json::{json, Value};

use crate::agent_checks::Asker;
use crate::app::Harness;
use crate::layout::LayoutGlobal as _;
use crate::providers::ProviderId;
use crate::terminal::service::PaneCall;

mod worker_work;
mod start;
mod messages;
mod reports;
mod resume;
mod stalls;
mod landing;
mod workers;
use reports::{criteria_of, ended_word, some_criterion_not_met, some_criterion_proven, steps_title};
#[cfg(test)]
pub(crate) use reports::wake_text;
#[cfg(test)]
pub(crate) use worker_work::own_changes;
pub(crate) use resume::CONTINUE_TEXT;
pub(crate) use stalls::stopped_without_reporting;
#[cfg(test)]
pub(crate) use stalls::NUDGE_TEXT;
pub(crate) use workers::{WorkerLive, marks_by_lead, worker_live};
#[cfg(test)]
pub(crate) use workers::{own_task, task_marks, workers_view};

use worker_work::{archive_lead_task_worktrees, commits_of, cut_writer_worktree, judge, land_tasks,
    release_task_worktree, sweep_task_worktrees, worker_task};
#[cfg(test)]
pub(crate) use worker_work::{settle_unreported, Ended};
#[cfg(not(test))]
use worker_work::{settle_unreported, Ended};

/// The mode a session an agent starts runs in: `mode` as asked, unless the
/// parent's mode (`parent_mode` on `parent`) guards pushes and `mode` on
/// the new session's `provider` does not — then the least strict mode of
/// that provider, stricter than `mode`, that does (Muse's Auto becomes its
/// Ask). So a push from the new session needs the card its parent's would.
/// `None` when the provider has no such mode: the open is refused rather
/// than started with pushes unguarded.
pub(crate) fn push_guarded_mode(
    parent: ProviderId,
    parent_mode: aui_protocol::PermissionMode,
    provider: ProviderId,
    mode: aui_protocol::PermissionMode,
) -> Option<aui_protocol::PermissionMode> {
    let guards = |id: ProviderId, mode| id.descriptor().mode(mode).is_some_and(|declared| declared.guards_push);
    if !guards(parent, parent_mode) || guards(provider, mode) {
        return Some(mode);
    }
    provider
        .descriptor()
        .modes
        .iter()
        .filter(|declared| declared.guards_push && core::permission_rank(declared.id) < core::permission_rank(mode))
        .max_by_key(|declared| core::permission_rank(declared.id))
        .map(|declared| declared.id)
}

/// A task's worker's mode: never more permitted than its lead's
/// ([`core::child_mode`]), and guarding pushes where the lead's does
/// ([`push_guarded_mode`]). `None` when the worker's provider cannot.
fn worker_mode(task: &Task, lead_mode: aui_protocol::PermissionMode) -> Option<aui_protocol::PermissionMode> {
    let mode = core::child_mode(lead_mode, task.role);
    match (ProviderId::parse_known(&task.lead_provider), ProviderId::parse_known(&task.provider)) {
        (Some(lead), Some(worker)) => push_guarded_mode(lead, lead_mode, worker, mode),
        _ => Some(mode),
    }
}

/// The refusal for an open [`push_guarded_mode`] cannot place.
fn push_unguarded(provider: ProviderId) -> Refusal {
    Refusal::new(
        Code::WrongState,
        format!("{} has no mode here that asks before a push, as yours does: do this here, or ask the person to open it", provider.label()),
    )
}

/// A wake of a lead that is not finished ([`Harness::wake_lead`]).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Waking {
    /// Its turn runs: it is told once that ends.
    Due,
    /// It was due, and the person stopped that turn: nothing starts by
    /// itself until they send something, or something else settles.
    Stopped,
    /// Its message is being written; `again` when more settled since.
    /// `tries`: how often the same news was sent and started no turn.
    Writing { again: bool, tries: u32 },
    /// Its message left. The lead has heard `news` once a turn starts on it
    /// ([`Harness::lead_turn_began`]); a send that was refused (a billing
    /// question, a missing folder, a hand-off) never starts one.
    Sent { news: Vec<Task>, again: bool, at: i64, tries: u32 },
    /// The turn it started failed (a usage limit, the service down), so it
    /// was not heard. It is told again after a while, after the person's
    /// next turn there, or when something else settles.
    Failed { news: Vec<Task>, at: i64 },
}

/// What the person can do for a worker's task from its session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkerOffer {
    pub task: String,
    pub lead: String,
    /// It ended, did not land and has a branch of its own: Mark as merged.
    pub merged: bool,
    /// Baaz stopped it at its budget: Give it more.
    pub more: bool,
}

/// What the app keeps of orchestration in memory: which live session is
/// which task's worker (the database is the truth; this answers "is this
/// session a worker?" on every event without a read). Owned by the
/// session registry.
#[derive(Default)]
pub(crate) struct Orchestra {
    /// Worker session id → task id.
    pub workers: HashMap<String, String>,
    /// docs/90 workers whose task ended while their turn still runs,
    /// each held until it has ([`Harness::release_after_turn`]).
    pub(crate) ending: std::collections::HashSet<String>,
    /// Plan 101 F7, F8: what the ⋯ menu of a worker's session offers for its
    /// task. By worker session id, set with the lead's
    /// Workers block ([`Harness::refresh_workers`]) and when Baaz opens;
    /// goes with the session ([`Harness::forget_session_messages`]).
    pub(crate) worker_offers: HashMap<String, WorkerOffer>,
    /// Plan 101 F4: the wakes not finished, by lead session.
    pub(crate) waking: HashMap<String, Waking>,
    /// What the wake a lead's latest turn started on told it, by lead
    /// session: not heard after all if that turn fails, which is known only
    /// after it ended.
    pub(crate) told: HashMap<String, Vec<Task>>,
    /// docs/90 6.2: what sessions sent each other and their receivers have
    /// not settled yet (the throttle).
    pub inbox: Inbox,
    /// docs/90 6.3: who asked to be told when which session finishes.
    pub watches: Watches,
    /// docs/90 11.8: sessions being opened in the background for a
    /// message, and what waits on each: one open per session, however many
    /// messages (or the person's own click) arrive meanwhile. An entry goes
    /// when its open lands or fails.
    opening: HashMap<String, Vec<Opened>>,
    /// docs/90 12.3: the sessions an agent opened (`session_new`,
    /// `delegate`), which open none of their own unless the person asks
    /// there. by session id,
    /// for the launch; filled at boot from the `opened` and `tasks` tables
    /// ([`Harness::load_branches`]). Never shortened: an archived session
    /// can come back.
    pub agent_opened: std::collections::HashSet<String>,
    /// docs/90 12.3: when each session last opened others, by the opener's
    /// id. Goes with it ([`Harness::forget_session_messages`]).
    pub opens: Hourly<String>,
    /// docs/90 12.3: when one session's agent last woke another, by (from,
    /// to): its messages, and Baaz's notices that it finished. An entry goes
    /// when either leaves the list.
    pub wakes: Hourly<(String, String)>,
    /// Plan 101 F1/F3: tasks a `task_land` is under way for, by (the
    /// session that called, task id): one that names another's task never
    /// holds up its real lead. With what that land waits for now (the person's card, the check). A
    /// second `task_land` naming one answers `already_landing` and starts
    /// nothing. An entry goes when its land ends.
    pub(crate) landing: HashMap<(String, String), String>,
    /// Plan 101 F3: queued tasks whose worker cannot open until the person
    /// answers a card (the project's setup), by task id, with that step:
    /// `delegate` and `task_status` say `waiting_for_you`. An entry goes
    /// when the person answers, or the setup step ends.
    pub(crate) waiting_for_you: HashMap<String, String>,
    /// Plan 101 F3: the cards up now for a check or a setup a project
    /// declares, by (session, which, command), with the asks that joined each: one card per command, and its answer
    /// goes to every ask ([`Harness::ask_declared`]).
    pub(crate) check_asks: HashMap<(String, crate::project_run::Declared, String), Vec<crate::agent_checks::DeclaredReply>>,
    /// Plan 101 V3, V4: the projects Baaz serves to look at their screens.
    pub(crate) walks: crate::walks::Walks,
}

/// docs/90 12.3: how many sessions one session's agent may open in an hour.
pub(crate) const OPENS_AN_HOUR: usize = 5;

/// docs/90 12.3: how many messages an hour one session's agent may send
/// another.
pub(crate) const MESSAGES_AN_HOUR: usize = 10;

/// When something happened in the last hour, by what it is counted for:
/// what bounds agents that start or wake each other (docs/90 12.3). Counts
/// agents' calls only; nothing the person does passes here. Kept for the
/// launch.
pub(crate) struct Hourly<K>(HashMap<K, Vec<i64>>);

impl<K> Default for Hourly<K> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<K: std::hash::Hash + Eq> Hourly<K> {
    const HOUR_MS: i64 = 60 * 60 * 1000;

    /// `Err` with the minutes until there is room again when `key` already
    /// has `most` in the hour before `now`.
    pub fn room(&self, key: &K, most: usize, now: i64) -> Result<(), i64> {
        let recent: Vec<i64> = self.0.get(key).into_iter().flatten().copied().filter(|at| now - at < Self::HOUR_MS).collect();
        match recent.len().checked_sub(most) {
            None => Ok(()),
            Some(over) => Err((recent[over] + Self::HOUR_MS - now + 59_999) / 60_000),
        }
    }

    pub fn note(&mut self, key: K, now: i64) {
        let times = self.0.entry(key).or_default();
        times.retain(|at| now - at < Self::HOUR_MS);
        times.push(now);
    }

    /// The one noted at `at` did not happen after all.
    pub fn take_back(&mut self, key: &K, at: i64) {
        if let Some(times) = self.0.get_mut(key) {
            if let Some(index) = times.iter().rposition(|noted| *noted == at) {
                times.remove(index);
            }
        }
    }

    pub fn forget(&mut self, gone: impl Fn(&K) -> bool) {
        self.0.retain(|key, _| !gone(key));
    }
}

/// How a mode reads in a sentence for the person or an agent.
fn mode_word(mode: aui_protocol::PermissionMode) -> &'static str {
    match mode {
        aui_protocol::PermissionMode::DenyUnmatched => "Read-only",
        aui_protocol::PermissionMode::AllowAll => "Full access",
        aui_protocol::PermissionMode::PromptUnmatched => "Ask",
        aui_protocol::PermissionMode::OnRequest => "Auto",
    }
}

/// What runs when a background open ends: the session's live id, or why
/// not.
type Opened = Box<dyn FnOnce(&mut Harness, Result<String, String>, &mut Context<Harness>)>;

/// Why the person decides before one session's agent wakes another.
struct WakeAsk {
    /// The mode the other stands in, or would open in.
    mode: aui_protocol::PermissionMode,
    /// It is another project's.
    away: bool,
    /// For the card.
    why: String,
}

/// docs/90 6.3 (research Gap 11): `session_watch` with `notify` —
/// watched session → the sessions waiting to be told when it next finishes
/// a turn or is closed, each until its watch expires ([`Watches::FOR_MS`]).
/// One notice per watch: it is taken when it fires.
#[derive(Default)]
pub(crate) struct Watches {
    by_watched: HashMap<String, Vec<(String, i64)>>,
}

impl Watches {
    /// How long a watch lasts: 12 hours, as Claude Code's own.
    pub const FOR_MS: i64 = 12 * 60 * 60 * 1000;

    /// `watcher` waits for `watched`, from `now`; a second ask renews it.
    pub fn add(&mut self, watched: &str, watcher: &str, now: i64) {
        let list = self.by_watched.entry(watched.to_owned()).or_default();
        list.retain(|(who, _)| who != watcher);
        list.push((watcher.to_owned(), now + Self::FOR_MS));
    }

    /// `watched` finished (or closed) at `now`: the watchers to tell, each
    /// once; expired watches go unsaid.
    pub fn take(&mut self, watched: &str, now: i64) -> Vec<String> {
        self.by_watched.remove(watched).unwrap_or_default().into_iter().filter(|(_, until)| *until > now).map(|(who, _)| who).collect()
    }

    /// `sessions` left the list as watchers: their watches go.
    pub fn forget_watchers(&mut self, sessions: &[String]) {
        for list in self.by_watched.values_mut() {
            list.retain(|(who, _)| !sessions.contains(who));
        }
        self.by_watched.retain(|_, list| !list.is_empty());
    }

    /// Who waits on `watched` now.
    #[cfg(test)]
    pub fn watchers(&self, watched: &str, now: i64) -> Vec<String> {
        self.by_watched.get(watched).map(|list| list.iter().filter(|(_, until)| *until > now).map(|(who, _)| who.clone()).collect()).unwrap_or_default()
    }
}

/// docs/90 6.2 (research Gap 11): the messages one session sent another
/// that the receiver has not finished a turn on yet, by receiver — the loop
/// guard Claude Code's own cross-session messaging keeps: the same text from
/// the same sender while it still waits there is dropped, and at most
/// [`Inbox::MOST`] wait. Drained when the receiver's turn settles
/// ([`Inbox::settled`]); a session that leaves the list takes its queue,
/// and its own messages in others', with it ([`Inbox::forget`]).
#[derive(Default)]
pub(crate) struct Inbox {
    /// Receiver session id → (sender session id, text), oldest first.
    pending: HashMap<String, Vec<(String, String)>>,
}

impl Inbox {
    /// How many messages may wait on one receiver.
    pub const MOST: usize = 50;

    /// Take one message from `from` to `to`, or say why not: the same text
    /// from the same sender already waits there, or [`Self::MOST`] do.
    pub fn admit(&mut self, from: &str, to: &str, words: &str) -> Result<(), Refusal> {
        let queue = self.pending.entry(to.to_owned()).or_default();
        if queue.iter().any(|(sender, text)| sender == from && text.trim() == words.trim()) {
            return Err(Refusal::new(Code::WrongState, "that session already has this exact message from you and has not finished with it; it was not sent again"));
        }
        if queue.len() >= Self::MOST {
            return Err(Refusal::new(Code::WrongState, format!("{} messages already wait on that session; it was not sent (wait for it to finish a turn)", Self::MOST)));
        }
        queue.push((from.to_owned(), words.to_owned()));
        Ok(())
    }

    /// `to` finished a turn: what waited on it has been read.
    pub fn settled(&mut self, to: &str) {
        self.pending.remove(to);
    }

    /// `sessions` left the list: their queues go, and so do the messages
    /// they sent that still wait elsewhere.
    pub fn forget(&mut self, sessions: &[String]) {
        for session in sessions {
            self.pending.remove(session);
        }
        for queue in self.pending.values_mut() {
            queue.retain(|(sender, _)| !sessions.contains(sender));
        }
        self.pending.retain(|_, queue| !queue.is_empty());
    }

    /// How many messages wait on `to`.
    #[cfg(test)]
    pub fn waiting(&self, to: &str) -> usize {
        self.pending.get(to).map_or(0, Vec::len)
    }
}

/// docs/90 5.7: `word` as an effort `provider` (its label) takes, in its
/// stored spelling (`"extra high"` → `"xhigh"`): one of `listed` when the
/// provider's levels have been read, else any level Baaz knows (the
/// provider checks it).
pub(crate) fn check_effort(provider: &str, word: &str, listed: &[String]) -> Result<String, Refusal> {
    let spelled = word.trim().to_lowercase().replace([' ', '-', '_'], "");
    let spelled = if spelled == "extrahigh" { "xhigh".to_owned() } else { spelled };
    let Some(effort) = baaz_core::projects::parse_effort(&spelled).and_then(|e| baaz_core::projects::effort_string(Some(e))) else {
        let known = if listed.is_empty() { "none, minimal, low, medium, high, xhigh, max, ultra".to_owned() } else { listed.join(", ") };
        return Err(Refusal::new(Code::BadArgument, format!("unknown effort `{word}`; {provider} takes {known} (agents_available lists them)")));
    };
    if !listed.is_empty() && !listed.contains(&effort) {
        return Err(Refusal::new(Code::BadArgument, format!("{provider} does not offer effort `{effort}` here; it takes {} (agents_available lists them)", listed.join(", "))));
    }
    Ok(effort)
}

/// `word` as a model of `provider` (its label), in the id the
/// provider takes. A person says "wonder" for `muse-wonder-1.0`, and an
/// agent passes the word on: it matches an id or name whole, else the first
/// listed model with all of its words. With nothing listed it passes as it
/// is; a word no listed model has is refused with the list.
pub(crate) fn check_model(provider: &str, word: &str, listed: &[(String, String)]) -> Result<String, Refusal> {
    let word = word.trim();
    let words = |text: &str| -> Vec<String> {
        text.to_lowercase().split(|c: char| !c.is_alphanumeric() && c != '.').filter(|w| !w.is_empty()).map(str::to_owned).collect()
    };
    let asked = words(word);
    if listed.is_empty() || asked.is_empty() {
        return Ok(word.to_owned());
    }
    let whole = listed.iter().find(|(id, name)| id == word || words(id) == asked || words(name) == asked);
    let part = || listed.iter().find(|(id, name)| {
        let has = [words(id), words(name)].concat();
        asked.iter().all(|w| has.contains(w))
    });
    match whole.or_else(part) {
        Some((id, _)) => Ok(id.clone()),
        None => Err(Refusal::new(
            Code::BadArgument,
            format!("{provider} has no model `{word}`; it has {} (omit model for its default)", listed.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>().join(", ")),
        )),
    }
}

/// A refusal as the tool's error text: its code first, so a lead can act
/// on the kind.
pub(crate) fn refuse(refusal: Refusal) -> String {
    let code = serde_json::to_value(refusal.code).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    format!("[{code}] {}", refusal.message)
}

pub(crate) fn now() -> i64 {
    baaz_core::clock::now_ms() as i64
}

fn text(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Whether a land's `reason`, given with `open` lines open, covers `line`.
#[cfg(test)]
pub(crate) fn covers(reason: &str, open: &[&str], line: &str) -> bool {
    landing::Accepting { reason: Some(reason.into()), open: open.iter().map(|&line| line.to_owned()).collect() }.covers(line)
}

/// Every task on file. Blocking.
pub(crate) fn all_tasks() -> Vec<Task> {
    with_db(|conn| crate::db::tasks::load_all(conn).unwrap_or_default()).unwrap_or_default()
}

/// Task `id` of `all`, for `session`: its lead, its worker, or whoever
/// reviews or follows it.
pub(crate) fn read_by<'a>(all: &'a [Task], id: &str, session: &str) -> Result<&'a Task, String> {
    let task = all.iter().find(|t| t.id == id).ok_or_else(|| format!("no task {id}"))?;
    let named = |t: &Task| t.id == id || t.reviews.as_deref() == Some(id) || t.after.iter().any(|a| a == id);
    if task.lead_session != session && !all.iter().any(|t| t.worker_session.as_deref() == Some(session) && named(t)) {
        return Err(format!("task {id} is another session's"));
    }
    Ok(task)
}

fn texts(params: &Value, key: &str) -> Vec<String> {
    match params.get(key) {
        Some(Value::Array(items)) => items.iter().filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)).collect(),
        Some(Value::String(one)) if !one.trim().is_empty() => vec![one.trim().to_owned()],
        _ => Vec::new(),
    }
}

/// docs/90 6.7: the most of a brief file Baaz reads.
const BRIEF_FILE_MOST: u64 = 256 * 1024;

/// docs/90 6.7: the text of `brief_file` — a file the lead wrote
/// so a long brief never has to survive as one escaped JSON string — when
/// it lies inside the session's folder `root` or a temp folder (`/tmp`,
/// the system temp dir), is text, and is at most 256 KB. A relative path is
/// read from `root`.
pub(crate) fn read_brief_file(path: &str, root: &std::path::Path) -> Result<String, Refusal> {
    let given = std::path::Path::new(path.trim());
    let full = if given.is_absolute() { given.to_path_buf() } else { root.join(given) };
    let real = std::fs::canonicalize(&full).map_err(|e| Refusal::new(Code::NotFound, format!("brief_file {}: {e}", full.display())))?;
    let allowed: Vec<std::path::PathBuf> = [root.to_path_buf(), std::env::temp_dir(), std::path::PathBuf::from("/tmp")]
        .into_iter()
        .filter_map(|dir| std::fs::canonicalize(dir).ok())
        .collect();
    if !allowed.iter().any(|dir| real.starts_with(dir)) {
        return Err(Refusal::new(Code::BadArgument, format!("brief_file must be inside this session's folder or /tmp, not {}", real.display())));
    }
    let meta = std::fs::metadata(&real).map_err(|e| Refusal::new(Code::NotFound, format!("brief_file {}: {e}", real.display())))?;
    if !meta.is_file() {
        return Err(Refusal::new(Code::BadArgument, format!("brief_file {} is not a file", real.display())));
    }
    if meta.len() > BRIEF_FILE_MOST {
        return Err(Refusal::new(Code::BadArgument, format!("brief_file is {} KB; at most {} KB", meta.len() / 1024, BRIEF_FILE_MOST / 1024)));
    }
    let text = std::fs::read_to_string(&real).map_err(|_| Refusal::new(Code::BadArgument, format!("brief_file {} is not UTF-8 text", real.display())))?;
    if text.trim().is_empty() {
        return Err(Refusal::new(Code::BadArgument, format!("brief_file {} is empty", real.display())));
    }
    Ok(text)
}

/// docs/90 6.7: the words of a call that takes them inline (`key`) or from
/// `brief_file`, or both (inline first): `None` when it has neither.
pub(crate) fn words_or_brief_file(params: &Value, key: &str, root: &std::path::Path) -> Result<Option<String>, Refusal> {
    let inline = text(params, key);
    let file = match text(params, "brief_file") {
        Some(path) => Some(read_brief_file(&path, root)?),
        None => None,
    };
    Ok(match (inline, file) {
        (Some(words), Some(file)) => Some(format!("{words}\n\n{}", file.trim_end())),
        (Some(words), None) => Some(words),
        (None, Some(file)) => Some(file.trim_end().to_owned()),
        (None, None) => None,
    })
}

/// Run `work` against baaz.db on the writer thread, from any thread.
pub(crate) fn with_db<R: Send + 'static>(work: impl FnOnce(&mut crate::db::Connection) -> R + Send + 'static) -> Option<R> {
    crate::db::call(crate::db::path(), move |opened| work(&mut opened.conn))
}

/// Tasks whose last save did not reach baaz.db (N-02), by id: the task as
/// Baaz meant to keep it and why the file refused. The Workers block reads
/// these over what the file holds, so it shows where the task really stands
/// and says the status could not be saved; the next save that lands takes
/// the task off. Never written to disk (the file is what refused).
static UNSAVED: std::sync::Mutex<Vec<(Task, String)>> = std::sync::Mutex::new(Vec::new());

/// Save `task`, or log why not and keep it in [`UNSAVED`]. True when saved.
/// Every orchestration save goes through here: a dropped save left the
/// block showing the old status with nothing said.
pub(crate) fn save_task(conn: &mut crate::db::Connection, task: &Task) -> bool {
    let mut unsaved = UNSAVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    unsaved.retain(|(kept, _)| kept.id != task.id);
    match crate::db::tasks::save(conn, task) {
        Ok(()) => true,
        Err(error) => {
            crate::baaz_log!("orchestra: task {} not saved as {} ({error})", task.id, task.status.as_str());
            unsaved.push((task.clone(), error.to_string()));
            false
        }
    }
}

/// `tasks` as read from the file, with each task whose save failed put back
/// as Baaz meant it, and the ids of those tasks.
pub(crate) fn with_unsaved(mut tasks: Vec<Task>) -> (Vec<Task>, Vec<String>) {
    let unsaved = UNSAVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut ids = Vec::new();
    for (kept, _) in unsaved.iter() {
        if let Some(slot) = tasks.iter_mut().find(|t| t.id == kept.id) {
            *slot = kept.clone();
            ids.push(kept.id.clone());
        }
    }
    (tasks, ids)
}

/// The words a row whose task could not be saved carries.
pub(crate) const NOT_SAVED: &str = "status not saved";

/// Mark the rows of `unsaved` tasks: "status not saved" before what else
/// they say.
pub(crate) fn mark_unsaved(rows: &mut [aui::transcript::WorkerRow], tasks: &[Task], unsaved: &[String]) {
    for task in tasks.iter().filter(|t| unsaved.contains(&t.id)) {
        let Some(worker) = task.worker_session.as_deref() else { continue };
        if let Some(row) = rows.iter_mut().find(|row| row.id.as_ref() == worker) {
            row.note = if row.note.is_empty() { NOT_SAVED.into() } else { format!("{NOT_SAVED} · {}", row.note).into() };
        }
    }
}

/// One task as a lead reads it: short.
pub(crate) fn task_summary(task: &Task, live: Option<&str>) -> Value {
    let mut v = json!({
        "task": task.id,
        "title": task.title,
        "provider": task.provider,
        "role": task.role.as_str(),
        "status": task.status.as_str(),
        "attempt": task.generation + 1,
        "budget": {"tokens": task.budget.tokens, "minutes": task.budget.minutes, "used_tokens": task.used_tokens},
    });
    let missing: Vec<&str> = task.inputs.iter().filter_map(|input| worker_work::not_there(input)).collect();
    if !missing.is_empty() {
        v["not_in_its_worktree"] = json!(missing);
    }
    if let Some(started) = task.started_at {
        v["minutes"] = json!((now() - started).max(0) / 60_000);
    }
    if let Some(worker) = &task.worker_session {
        v["session"] = json!(worker);
    }
    if let Some(line) = live {
        // docs/90 5.5: a running worker with no output yet reads
        // "starting", never as stalled.
        if task.status == Status::Running && line.starts_with("starting") {
            v["status"] = json!("starting");
        }
        v["now"] = json!(line);
    }
    if let Some(question) = &task.question {
        v["question"] = json!({"asks": question.text, "options": question.options, "of": question.to});
    }
    // Plan 101 V1: a review reads by its outcome, never as passed.
    if !task.role.writes() && matches!(task.status, Status::Passed | Status::Landed) {
        v["status"] = json!(ended_word(task));
    }
    if let Some(report) = &task.report {
        v["report"] = report.clone();
    }
    if let Some(verdict) = &task.verdict {
        v["verdict"] = verdict.clone();
    }
    v
}

struct CallerFacts {
    provider: ProviderId,
    mode: aui_protocol::PermissionMode,
    person_started_turn: bool,
}











#[cfg(test)]
mod needs_you_tests {
    use super::*;

    /// docs/95 8.2: the workers' spend as the block and the goal pill word
    /// it — billed dollars, an estimate at API prices, unpriced turns as
    /// A-056 says, including compaction spend before the first reply.
    #[test]
    fn the_workers_spend_reads_as_tokens_and_cost() {
        use baaz_core::db::usage_daily::Totals;
        let t = |turns, tokens, billed, estimate, unpriced| Totals { key: String::new(), turns, tokens_in: tokens, tokens_out: 0, cache_read: 0, cost_usd: billed, estimate_usd: estimate, unpriced_turns: unpriced, missing_costs: unpriced };
        assert_eq!(workers::cost_words(&t(0, 0, 0.0, 0.0, 0)), None);
        let unknown = Totals { missing_costs: 1, ..t(1, 25, 0.0, 0.0, 0) };
        assert_eq!(workers::cost_words(&unknown).as_deref(), Some("25 tokens · amount not reported"));
        assert_eq!(workers::cost_words(&t(0, 0, 0.45, 0.0, 0)).as_deref(), Some("0 tokens \u{b7} $0.45"));
        assert_eq!(workers::cost_words(&t(9, 1_234_000, 3.4, 0.0, 0)).as_deref(), Some("1.2M tokens \u{b7} $3.40"));
        assert_eq!(workers::cost_words(&t(2, 48_000, 0.0, 1.25, 0)).as_deref(), Some("48k tokens \u{b7} \u{2248} $1.25 at API prices"));
        assert_eq!(workers::cost_words(&t(1, 950, 0.0, 0.0, 1)).as_deref(), Some("950 tokens \u{b7} billed \u{b7} amount not reported"));
    }

    /// docs/90 6.7: a brief file is read from the session's folder
    /// (relative or absolute) or /tmp, and refused anywhere else, empty or
    /// missing; inline words come first when both are given.
    #[test]
    fn a_brief_file_is_read_only_from_the_folder_or_tmp() {
        let root = std::env::temp_dir().join(format!("baaz-brief-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let brief = "Add a \"Duplicate\" button; paths like C:\\x and \\n stay as written.";
        std::fs::write(root.join("brief.md"), brief).unwrap();
        assert_eq!(read_brief_file("brief.md", &root).unwrap(), brief, "relative to the folder");
        assert_eq!(read_brief_file(&root.join("brief.md").to_string_lossy(), &root).unwrap(), brief);
        let tmp = std::path::Path::new("/tmp").join(format!("baaz-brief-{}.md", std::process::id()));
        std::fs::write(&tmp, "from tmp").unwrap();
        assert_eq!(read_brief_file(&tmp.to_string_lossy(), std::path::Path::new("/nowhere")).unwrap(), "from tmp");
        assert_eq!(read_brief_file("/etc/hosts", &root).unwrap_err().code, Code::BadArgument, "outside the folder and /tmp");
        assert_eq!(read_brief_file("../../../../../../../../../../etc/hosts", &root).unwrap_err().code, Code::BadArgument, "no climbing out");
        assert_eq!(read_brief_file("absent.md", &root).unwrap_err().code, Code::NotFound);
        std::fs::write(root.join("empty.md"), "  \n").unwrap();
        assert!(read_brief_file("empty.md", &root).is_err(), "empty");
        let params = serde_json::json!({"task": "Short summary", "brief_file": "brief.md"});
        assert_eq!(words_or_brief_file(&params, "task", &root).unwrap().unwrap(), format!("Short summary\n\n{brief}"));
        assert_eq!(words_or_brief_file(&serde_json::json!({}), "task", &root).unwrap(), None);
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// docs/90 6.3: a watch fires once for each watcher, a renewed ask does
    /// not double it, an expired one goes unsaid, and a watcher that left
    /// the list is dropped.
    #[test]
    fn a_watch_fires_once_and_expires_after_twelve_hours() {
        let mut watches = Watches::default();
        watches.add("deploy", "lead", 0);
        watches.add("deploy", "lead", 10);
        watches.add("deploy", "other", 0);
        assert_eq!(watches.watchers("deploy", 1), ["lead", "other"]);
        assert_eq!(watches.take("deploy", 1), ["lead", "other"], "each once");
        assert!(watches.take("deploy", 2).is_empty(), "taken when it fired");
        watches.add("deploy", "lead", 0);
        assert!(watches.take("deploy", Watches::FOR_MS).is_empty(), "expired after 12 hours");
        watches.add("deploy", "lead", 0);
        watches.forget_watchers(&["lead".to_owned()]);
        assert!(watches.watchers("deploy", 1).is_empty(), "a watcher that left the list");
    }

    /// docs/90 6.2: the loop guard — an identical repeat from the same
    /// sender is dropped while it waits, another sender's or other words
    /// go, at most fifty wait, and a settled turn or a forgotten session
    /// lets them through again.
    #[test]
    fn the_inbox_drops_identical_repeats_and_caps_what_waits() {
        let mut inbox = Inbox::default();
        assert!(inbox.admit("a", "r", "deploy is green").is_ok());
        assert_eq!(inbox.admit("a", "r", " deploy is green ").unwrap_err().code, Code::WrongState, "an identical repeat waits already");
        assert!(inbox.admit("b", "r", "deploy is green").is_ok(), "another sender's is its own");
        inbox.settled("r");
        assert_eq!(inbox.waiting("r"), 0);
        assert!(inbox.admit("a", "r", "deploy is green").is_ok(), "read, so it may come again");
        for n in 1..Inbox::MOST {
            inbox.admit("a", "r", &format!("note {n}")).unwrap();
        }
        assert_eq!(inbox.waiting("r"), Inbox::MOST);
        assert!(inbox.admit("c", "r", "one more").is_err(), "at most fifty wait");
        inbox.admit("a", "other", "hi").unwrap();
        inbox.forget(&["a".to_owned()]);
        assert_eq!((inbox.waiting("r"), inbox.waiting("other")), (0, 0), "a forgotten sender's messages go too");
    }

    fn running(worker: &str) -> Task {
        Task {
            id: format!("task-{worker}"),
            lead_session: "lead".into(),
            lead_provider: "claude-code".into(),
            worker_session: Some(worker.to_owned()),
            provider: "codex".into(),
            status: Status::Running,
            title: "Build packs".into(),
            started_at: Some(0),
            ..Task::blank()
        }
    }

    /// docs/90 5.7: an effort is checked against the provider's own
    /// levels when they are known, and spelled as stored.
    #[test]
    fn an_asked_effort_is_checked_against_the_providers_levels() {
        let listed: Vec<String> = ["low", "medium", "high", "xhigh"].iter().map(|s| s.to_string()).collect();
        assert_eq!(super::check_effort("Muse", "xhigh", &listed).unwrap(), "xhigh");
        assert_eq!(super::check_effort("Muse", "Extra High", &listed).unwrap(), "xhigh");
        let refused = super::check_effort("Codex", "ultra", &listed).unwrap_err();
        assert_eq!(refused.code, Code::BadArgument);
        assert!(refused.message.contains("low, medium, high, xhigh"), "{}", refused.message);
        assert_eq!(super::check_effort("Codex", "turbo", &[]).unwrap_err().code, Code::BadArgument);
        assert_eq!(super::check_effort("Codex", "max", &[]).unwrap(), "max", "unlisted: the provider checks it");
    }

    /// N-02: a task save the file refuses is logged, the file keeps the old
    /// status, and the Workers block shows the status Baaz meant with
    /// "status not saved"; a later save that lands clears it.
    #[test]
    fn a_refused_task_save_shows_on_the_block_and_leaves_the_row() {
        let dir = std::env::temp_dir().join(format!("baaz-unsaved-task-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = crate::db::path_in(&dir);
        crate::db::as_writer(|| {
            let mut conn = crate::db::open_at(&path).expect("opens");
            let task = running("w-unsaved");
            assert!(save_task(&mut conn, &task));
            let mut passed = task.clone();
            passed.status = Status::Passed;
            conn.execute_batch("PRAGMA query_only = 1").unwrap();
            assert!(!save_task(&mut conn, &passed), "the read-only file refuses");
            let stored = crate::db::tasks::load(&conn, &task.id).unwrap().unwrap();
            assert_eq!(stored.status, Status::Running, "the row is unchanged");

            let (tasks, unsaved) = with_unsaved(vec![stored]);
            assert_eq!(tasks[0].status, Status::Passed, "the block reads what Baaz meant");
            let (mut rows, _) = workers_view(&tasks, 5 * 60_000, &HashMap::new(), &HashMap::new());
            mark_unsaved(&mut rows, &tasks, &unsaved);
            assert!(rows[0].note.starts_with(NOT_SAVED), "the row says so: {}", rows[0].note);

            conn.execute_batch("PRAGMA query_only = 0").unwrap();
            assert!(save_task(&mut conn, &passed));
            let (_, unsaved) = with_unsaved(vec![passed]);
            assert!(unsaved.is_empty(), "a save that lands clears the mark");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 1.6: a running worker waiting on an approval
    /// reads Needs you on its lead's row, with what it waits for; one not
    /// waiting reads Running; a settled task never reads Needs you from a
    /// leftover wait.
    #[test]
    fn a_worker_waiting_on_an_approval_reads_needs_you_on_its_lead() {
        let tasks = vec![running("w-1"), running("w-2")];
        let waiting = HashMap::from([("w-1".to_owned(), "Use baaz/session_search?".to_owned())]);
        let (rows, _) = workers_view(&tasks, 5 * 60_000, &waiting, &HashMap::new());
        assert_eq!(rows[0].state, aui::transcript::WorkerState::NeedsYou);
        assert_eq!((rows[0].note.as_ref(), rows[0].elapsed.as_ref()), ("Use baaz/session_search?", "5m"));
        assert_eq!(rows[1].state, aui::transcript::WorkerState::Running);
        let mut passed = running("w-1");
        passed.status = Status::Passed;
        let (rows, _) = workers_view(&[passed], 0, &waiting, &HashMap::new());
        assert_eq!(rows[0].state, aui::transcript::WorkerState::Passed, "only a running task asks");
    }

    /// A-066 (9 Dec audit): a worker whose criteria nothing proved
    /// reads "Finished, not checked", not "passed", under a summary that
    /// says none was met; one with a proven criterion still reads Passed,
    /// and so does a chain whose last step passed with proof.
    #[test]
    fn a_worker_with_nothing_proven_reads_finished_not_checked() {
        use aui::transcript::WorkerState;
        let line = |state: &str| json!({"criterion": "README has 12 lines", "state": state, "by": "nothing checks it"});
        let mut unproven = running("w-1");
        unproven.status = Status::Passed;
        unproven.verdict = Some(json!({"passed": true, "by": "the report", "criteria": [line("not proven"), line("not proven")]}));
        let mut proven = unproven.clone();
        proven.verdict = Some(json!({"passed": true, "by": "the check", "criteria": [line("met"), line("not proven")]}));
        let (rows, summary) = workers_view(&[unproven], 0, &HashMap::new(), &HashMap::new());
        assert_eq!(rows[0].state, WorkerState::Unchecked);
        assert_eq!(aui::transcript::workers_headline(&rows), "1 finished, not checked");
        assert_eq!(summary.len(), 1, "the summary still lists the criteria");
        let (rows, _) = workers_view(std::slice::from_ref(&proven), 0, &HashMap::new(), &HashMap::new());
        assert_eq!(rows[0].state, WorkerState::Passed);
        // Judged, and one is not met: neither passed nor unchecked.
        let mut held = proven;
        held.verdict = Some(json!({"passed": true, "by": "the check", "criteria": [line("met"), line("not met")]}));
        let (rows, _) = workers_view(std::slice::from_ref(&held), 0, &HashMap::new(), &HashMap::new());
        assert_eq!(rows[0].state, WorkerState::NotMet);
        assert!(wake_text(&[held], &[]).contains("): finished, not met"));
    }

    /// Seen live 11 Dec: the lead's wake ("From Baaz") still said "Count
    /// README lines (codex, helper): passed" over two "not proven" lines,
    /// the words the Workers block stopped using for A-066. It says
    /// "finished, not checked" there too; a proven task still says passed.
    #[test]
    fn the_leads_wake_says_finished_not_checked_when_nothing_is_proven() {
        let line = |state: &str| json!({"criterion": "README has 12 lines", "state": state, "by": "nothing checks it"});
        let mut unproven = running("w-1");
        unproven.status = Status::Passed;
        unproven.verdict = Some(json!({"passed": true, "by": "the report", "criteria": [line("not proven"), line("not proven")]}));
        let mut proven = unproven.clone();
        proven.verdict = Some(json!({"passed": true, "by": "the check", "criteria": [line("met"), line("not proven")]}));
        let text = wake_text(&[unproven], &[]);
        assert!(text.contains("): finished, not checked"), "{text}");
        assert!(!text.contains("): passed"), "{text}");
        assert!(wake_text(&[proven], &[]).contains("): passed"));
    }

    /// Plan 101 V1: Acme's reviewers said "hold, 2 P0" and every
    /// surface said passed. Each words a review from its outcome.
    #[test]
    fn a_review_that_holds_is_never_worded_passed() {
        use aui::transcript::WorkerState;
        let review = |report: Value| Task { role: Role::Reviewer, title: "Review Phase C".into(), status: Status::Passed, started_at: Some(0), updated_at: 3 * 60_000, report: Some(report), verdict: Some(json!({"by": "the report", "criteria": []})), ..running("w-1") };
        let hold = review(json!({"result": "Hold Phase C", "outcome": "hold", "findings": [{"severity": "P0", "where": "/trip", "evidence": "two filled primaries"}, {"severity": "P1", "evidence": "a word breaks"}], "not_checked": ["390 wide"]}));
        let (rows, summary) = workers_view(std::slice::from_ref(&hold), 9 * 60_000, &HashMap::new(), &HashMap::new());
        assert_eq!((rows[0].state, rows[0].note.as_ref(), rows[0].elapsed.as_ref()), (WorkerState::Held, "1 P0 · 1 P1", "3m"));
        assert_eq!(summary[0].title.as_ref(), "Review Phase C: hold · 1 P0 · 1 P1");
        let wake = wake_text(std::slice::from_ref(&hold), &[]);
        assert!(wake.contains("Review Phase C (codex, reviewer): hold · 1 P0 · 1 P1") && wake.contains("P0 · /trip: two filled primaries") && wake.contains("did not look at: 390 wide") && !wake.contains("): passed"), "{wake}");
        assert!(wake.contains("Do not land work a reviewer holds") && !wake.contains("including work marked"), "{wake}");
        let status = task_summary(&hold, None).to_string();
        assert!(status.contains("hold · 1 P0 · 1 P1") && !status.contains("passed"), "{status}");
        let accept = review(json!({"outcome": "accept"}));
        assert_eq!(workers_view(std::slice::from_ref(&accept), 0, &HashMap::new(), &HashMap::new()).0[0].state, WorkerState::Accepted);
        assert!(wake_text(&[accept], &[]).contains("reviewer): accepted"));
        // Its last reply taken for a report has no outcome: never a pass.
        let none = review(json!({"result": "I would hold this"}));
        assert_eq!(workers_view(std::slice::from_ref(&none), 0, &HashMap::new(), &HashMap::new()).0[0].state, WorkerState::Unchecked);
        assert_eq!(task_summary(&none, None)["status"], "finished, not checked", "nor to its lead's task_status");
        assert!(wake_text(&[none], &[]).contains("finished, not checked"));
        // Folded with the steps around it, a hold still shows.
        let step = |id: &str, after: &str| Task { id: id.into(), after: vec![after.into()], role: Role::Helper, status: Status::Passed, title: id.into(), ..running("w-9") };
        let chain = [Task { id: "write".into(), role: Role::Writer, status: Status::Passed, ..running("w-8") }, Task { id: "review".into(), after: vec!["write".into()], ..hold }, step("notes", "review")];
        let (rows, _) = workers_view(&chain, 0, &HashMap::new(), &HashMap::new());
        assert_eq!((rows.len(), rows[0].state), (1, WorkerState::Held));
    }

    /// Plan 101 V2: the lead says how a criterion is proven; without a word
    /// from it Baaz guesses from the text, and an unknown word is refused.
    #[test]
    fn an_explicit_proof_overrides_the_guess() {
        let params = json!({"criteria": ["the tests pass", {"text": "the tests pass at 390 wide", "proof": "screen"}, {"text": "it looks calm", "proof": "reviewer"}, {"text": "prices are right", "proof": "person"}]});
        let proofs: Vec<Proof> = criteria_of(&params, "criteria").unwrap().into_iter().map(|c| c.proof).collect();
        assert_eq!(proofs, [Proof::Check, Proof::Screen, Proof::Reviewer, Proof::User]);
        for bad in [json!({"criteria": [{"text": "x", "proof": "vibes"}]}), json!({"criteria": [{"proof": "check"}]})] {
            assert_eq!(criteria_of(&bad, "criteria").unwrap_err().code, Code::BadArgument, "{bad}");
        }
    }

    /// docs/90 5.5: on a frozen clock, a running
    /// row's minutes count from its start to now, so a later refresh reads
    /// more; a settled one stops at its settling; a worker with no output
    /// reads Starting, an idle one "idle".
    #[test]
    fn a_workers_minutes_tick_from_its_start_and_stop_when_it_settles() {
        use aui::transcript::WorkerState;
        let none: HashMap<String, String> = HashMap::new();
        let still: HashMap<String, WorkerLive> = HashMap::new();
        let working = running("w-1");
        let mut stopped = running("w-2");
        stopped.status = Status::Stopped;
        stopped.updated_at = 3 * 60_000;
        let tasks = vec![working, stopped];
        let at = |now: i64, live: &HashMap<String, WorkerLive>| workers_view(&tasks, now, &none, live).0;
        let rows = at(5 * 60_000, &still);
        assert_eq!((rows[0].elapsed.as_ref(), rows[1].elapsed.as_ref()), ("5m", "3m"));
        let rows = at(85 * 60_000, &still);
        assert_eq!(rows[0].elapsed.as_ref(), "1h 25m", "the running row ticked");
        assert_eq!((rows[1].state, rows[1].elapsed.as_ref()), (WorkerState::Stopped, "3m"), "a stopped worker's clock stopped (F-084)");
        let rows = at(4 * 60_000, &HashMap::from([("w-1".to_owned(), WorkerLive::Starting)]));
        assert_eq!(rows[0].state, WorkerState::Starting, "no output yet reads starting, never stalled");
        let rows = at(4 * 60_000, &HashMap::from([("w-1".to_owned(), WorkerLive::Idle)]));
        assert_eq!((rows[0].state, rows[0].note.as_ref(), rows[0].elapsed.as_ref()), (WorkerState::Running, "idle", "4m"));
    }

    /// docs/90 5.5 (D32): a chain whose every task settled reads as one
    /// row, its steps joined; while any of it runs, each task has its row.
    #[test]
    fn a_finished_chain_folds_to_one_row() {
        use aui::transcript::WorkerState;
        let none: HashMap<String, String> = HashMap::new();
        let still: HashMap<String, WorkerLive> = HashMap::new();
        let mut write = running("w-write");
        write.title = "Write it".into();
        write.status = Status::Passed;
        write.updated_at = 4 * 60_000;
        let mut review = running("w-review");
        review.id = "task-review".into();
        review.title = "Review it".into();
        review.provider = "muse".into();
        review.after = vec![write.id.clone()];
        let other = Task { id: "task-other".into(), title: "Other".into(), worker_session: Some("w-other".into()), ..running("w-other") };
        let rows = workers_view(&[write.clone(), review.clone(), other.clone()], 10 * 60_000, &none, &still).0;
        assert_eq!(rows.len(), 3, "the chain still runs: one row each");
        review.status = Status::Passed;
        review.updated_at = 9 * 60_000;
        let rows = workers_view(&[write, review, other], 10 * 60_000, &none, &still).0;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!((rows[0].title.as_ref(), rows[0].provider.as_ref(), rows[0].state, rows[0].elapsed.as_ref()), ("Write it → Review it", "Codex · Muse", WorkerState::Passed, "9m"));
        assert_eq!(rows[1].title.as_ref(), "Other", "an unlinked task keeps its own row");
    }

    /// docs/90 5.13: the lead stopped a queued reviewer before it
    /// started and sent a successor after the same writer. Finished, the
    /// chain reads what ran: one row, each step once, Passed, timed from
    /// the writer's start to the last end.
    #[test]
    fn a_finished_chain_with_a_replaced_step_reads_what_ran() {
        use aui::transcript::WorkerState;
        let none: HashMap<String, String> = HashMap::new();
        let still: HashMap<String, WorkerLive> = HashMap::new();
        let mut write = running("w-write");
        write.title = "Day notes".into();
        write.status = Status::Passed;
        write.started_at = Some(60_000);
        write.updated_at = 7 * 60_000;
        let mut replaced = running("w-review-1");
        replaced.id = "task-review-1".into();
        replaced.title = "Review day notes".into();
        replaced.provider = "muse".into();
        replaced.after = vec![write.id.clone()];
        replaced.worker_session = None;
        replaced.started_at = None;
        replaced.status = Status::Stopped;
        replaced.updated_at = 3 * 60_000;
        let mut review = running("w-review-2");
        review.id = "task-review-2".into();
        review.title = "Review day notes".into();
        review.provider = "muse".into();
        review.after = vec![write.id.clone()];
        review.started_at = Some(7 * 60_000);
        review.status = Status::Passed;
        review.updated_at = 14 * 60_000;
        let rows = workers_view(&[write.clone(), replaced.clone(), review.clone()], 20 * 60_000, &none, &still).0;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!((rows[0].title.as_ref(), rows[0].state, rows[0].elapsed.as_ref()), ("Day notes → Review day notes", WorkerState::Passed, "13m"));
        // The header counts the two steps that ran, not the one row.
        assert_eq!(aui::transcript::workers_headline(&rows), "2 passed");
        assert_eq!(rows[0].id.as_ref(), "w-review-2");
        // Had the first reviewer run before it was stopped, its stop is the
        // chain's; the two reviewers are still siblings, named once.
        replaced.started_at = Some(2 * 60_000);
        replaced.worker_session = Some("w-review-1".into());
        let rows = workers_view(&[write, replaced, review], 20 * 60_000, &none, &still).0;
        assert_eq!((rows[0].title.as_ref(), rows[0].state), ("Day notes → Review day notes", WorkerState::Stopped));
    }
}
