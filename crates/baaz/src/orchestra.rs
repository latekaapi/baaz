//! Orchestration, the app half (docs/85 Stage 14, D-Q6 option B): the lead
//! and worker tools on the bridge, carried out on sessions.
//!
//! A lead session delegates a task to a worker session on any provider; the
//! task is a row in baaz.db ([`baaz_core::tasks`], [`crate::db::tasks`]),
//! its side effects go through the outbox, and the worker's session is an
//! ordinary Baaz session opened in the background
//! ([`Harness::open_worker`]): the person is never moved to it.
//!
//! * The caller is the bridge's session (rule 20): a lead is whoever calls
//!   `delegate`; a worker is the session a task row names.
//! * Every refusal carries a typed code ([`baaz_core::tasks::Code`]).
//! * The database is read and written off the UI thread; this module hops
//!   back to it to touch sessions.

use mcp_bridge::names;
use std::collections::HashMap;

use baaz_core::tasks::{self as core, Budget, Code, Criterion, Effect, Proof, Refusal, Role, Status, Task};
use gpui::{AppContext as _, Context};
use serde_json::{json, Value};

use crate::app::Harness;
use crate::layout::LayoutGlobal as _;
use crate::providers::ProviderId;
use crate::terminal::service::PaneCall;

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

/// What the app keeps of orchestration in memory: which live session is
/// which task's worker (the database is the truth; this answers "is this
/// session a worker?" on every event without a read). Owned by the
/// session registry.
#[derive(Default)]
pub(crate) struct Orchestra {
    /// Worker session id → task id.
    pub workers: HashMap<String, String>,
    /// docs/90 F-354: workers whose task ended while their turn still runs,
    /// each held until it has ([`Harness::release_after_turn`]).
    pub(crate) ending: std::collections::HashSet<String>,
    /// docs/90 6.2: what sessions sent each other and their receivers have
    /// not settled yet (the throttle).
    pub inbox: Inbox,
    /// docs/90 6.3: who asked to be told when which session finishes.
    pub watches: Watches,
    /// docs/90 11.8 (F-144): sessions being opened in the background for a
    /// message, and what waits on each: one open per session, however many
    /// messages (or the person's own click) arrive meanwhile. An entry goes
    /// when its open lands or fails.
    opening: HashMap<String, Vec<Opened>>,
    /// docs/90 12.3 (A-03): the sessions an agent opened (`session_new`,
    /// `delegate`), which open none of their own unless the person asks
    /// there. Rule 10: by session id,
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

/// docs/90 6.3 (F-091, research Gap 11): `session_watch` with `notify` —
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

/// F-340: `word` as a model of `provider` (its label), in the id the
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
fn refuse(refusal: Refusal) -> String {
    let code = serde_json::to_value(refusal.code).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    format!("[{code}] {}", refusal.message)
}

pub(crate) fn now() -> i64 {
    baaz_core::clock::now_ms() as i64
}

fn text(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn texts(params: &Value, key: &str) -> Vec<String> {
    match params.get(key) {
        Some(Value::Array(items)) => items.iter().filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)).collect(),
        Some(Value::String(one)) if !one.trim().is_empty() => vec![one.trim().to_owned()],
        _ => Vec::new(),
    }
}

/// docs/90 6.7 (F-136): the most of a brief file Baaz reads.
const BRIEF_FILE_MOST: u64 = 256 * 1024;

/// docs/90 6.7 (F-136): the text of `brief_file` — a file the lead wrote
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

/// One task as a lead reads it: short (rule 19).
pub(crate) fn task_summary(task: &Task, live: Option<&str>) -> Value {
    let mut v = json!({
        "task": task.id,
        "title": task.title,
        "provider": task.provider,
        "role": task.role.as_str(),
        "status": task.status.as_str(),
        "attempt": task.generation + 1,
    });
    if let Some(started) = task.started_at {
        v["minutes"] = json!((now() - started).max(0) / 60_000);
    }
    if let Some(worker) = &task.worker_session {
        v["session"] = json!(worker);
    }
    if let Some(line) = live {
        // docs/90 5.5 (F-112): a running worker with no output yet reads
        // "starting", never as stalled.
        if task.status == Status::Running && line.starts_with("starting") {
            v["status"] = json!("starting");
        }
        v["now"] = json!(line);
    }
    if let Some(report) = &task.report {
        v["report"] = report.clone();
    }
    if let Some(verdict) = &task.verdict {
        v["verdict"] = verdict.clone();
    }
    v
}

impl Harness {
    /// The service's hook for an orchestration tool.
    pub(crate) fn orchestra_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        match call.tool.as_str() {
            names::AGENTS_AVAILABLE => {
                let answer = self.agents_available(cx);
                call.answer(Ok(answer));
            }
            names::DELEGATE => self.delegate_call(call, cx),
            names::TASK_STATUS => self.task_status_call(call, cx),
            names::TASK_STOP => self.task_stop_call(call, cx),
            names::TASK_SEND => self.task_send_call(call, cx),
            names::SESSION_LIST => {
                let answer = self.session_list_answer(&call.session, &call.root, &call.params, cx);
                call.answer(Ok(answer));
            }
            names::SESSION_SEND => match (text(&call.params, "session").or_else(|| text(&call.params, "sessionId")), text(&call.params, "text")) {
                (Some(to), Some(words)) => self.session_send_call(call, to, words, cx),
                _ => call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the session and the text")))),
            },
            names::SESSION_WATCH => self.session_watch_call(call, cx),
            names::SESSION_NEW => self.session_new_call(call, cx),
            names::TASK_WAIT => self.task_wait_call(call, cx),
            names::TASK_LAND => self.task_land_call(call, cx),
            names::REPORT => self.report_call(call, cx),
            names::ESCALATE => self.escalate_call(call, cx),
            other => call.answer(Err(refuse(Refusal::new(Code::NotFound, format!("{other} is not built yet"))))),
        }
    }

    /// `session_list` (docs/90 6.1, F-090): Baaz's sessions as the person
    /// sees them in the sidebar — the shown title (their rename first, then
    /// the generated one: the row's label), provider, project, state, and
    /// whether a turn runs and whether it is open in Baaz (what
    /// `session_send` and `session_watch` need). Newest first, this project
    /// unless `scope` is `all`; hidden, archived and side sessions are left
    /// out. Read on every call, so a rename shows on the next one.
    pub(crate) fn session_list_answer(&self, caller: &str, root: &std::path::Path, params: &Value, cx: &gpui::App) -> Value {
        const MOST: usize = 40;
        let list = self.session_list.read(cx);
        let all = text(params, "scope").as_deref() == Some("all");
        let root = root.to_string_lossy();
        let project = list.projects.resolve(Some(&root), None).map(|p| p.id.clone());
        let live: HashMap<String, bool> = self
            .registry
            .runtimes(self.active.as_ref(), cx)
            .iter()
            .map(|rt| {
                let rt = rt.read(cx);
                (rt.session_id.clone(), rt.working())
            })
            .collect();
        let mut rows: Vec<&baaz_core::sidebar::SessionEntry> = list
            .sessions
            .iter()
            .filter(|row| !row.hidden && !row.archived && !row.side_marker && !list.side_sessions.contains(&row.id))
            .filter(|row| all || project.is_none() || row.project == project)
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.updated));
        let total = rows.len();
        let sessions: Vec<Value> = rows
            .into_iter()
            .take(MOST)
            .map(|row| {
                let running = live.get(&row.id).copied().unwrap_or(row.running);
                let state = match row.session_state() {
                    baaz_core::sidebar::SessionState::NeedsYou(baaz_core::sidebar::NeedKind::Approval) => "needs the person (an approval)",
                    baaz_core::sidebar::SessionState::NeedsYou(baaz_core::sidebar::NeedKind::Question) => "needs the person (a question)",
                    _ if running => "working",
                    baaz_core::sidebar::SessionState::Failed => "failed",
                    _ => "idle",
                };
                let mut v = json!({
                    "session": row.id,
                    "link": baaz_core::origin::session_link(&row.id),
                    "title": row.label,
                    "provider": row.provider.as_str(),
                    "state": state,
                    "running": running,
                    "open": live.contains_key(&row.id),
                });
                if let Some(name) = &row.project_name {
                    v["project"] = json!(name);
                }
                if row.id == caller {
                    v["you"] = json!(true);
                }
                v
            })
            .collect();
        let mut answer = json!({"sessions": sessions, "scope": if all || project.is_none() { "all" } else { "project" }});
        if total > MOST {
            answer["more"] = json!(format!("{} older sessions not listed", total - MOST));
        }
        answer
    }

    /// `session_new` (owner 2026-11-28, twice): a new session that runs the
    /// agent's prompt at once, nested under the session that opened it in
    /// the sidebar (the `opened` table keeps that across restarts). It
    /// opens in the background like a worker ([`Self::open_worker`]) — the
    /// person stays where they are — but carries no task: nothing checks it
    /// or wakes the caller. It opens in the caller's folder, on the
    /// caller's provider unless another is named, in the caller's
    /// permission mode. With `draft` the prompt instead waits in its
    /// composer, unsent (a parcel keyed to its id). A toast offers Open.
    ///
    /// docs/90 12.3 (A-03): a session an agent opened opens none of its own
    /// except in a turn the person started there (12.9), and one session opens at most [`OPENS_AN_HOUR`].
    fn session_new_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let Some(prompt) = text(&call.params, "prompt").filter(|p| !p.trim().is_empty()) else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "give the prompt the new session should start from"))));
        };
        let Some(caller) = self.registry.find_runtime(self.active.as_ref(), &call.session, cx) else {
            return call.answer(Err(refuse(Refusal::new(Code::NotFound, "your session is not open in Baaz"))));
        };
        let (caller_provider, mode) = {
            let rt = caller.read(cx);
            (rt.provider_kind(), rt.mode())
        };
        let provider_id = match text(&call.params, "provider") {
            Some(named) => match crate::providers::ProviderId::parse_known(&named) {
                Some(id) => id,
                None => return call.answer(Err(refuse(Refusal::new(Code::BadArgument, format!("unknown provider `{named}` (agents_available lists them)"))))),
            },
            None => caller_provider,
        };
        // docs/90 12.9 (b): unless the person asks for it here.
        let opened_by_agent = self.registry.orchestra.agent_opened.contains(&call.session) || self.registry.orchestra.workers.contains_key(&call.session);
        if opened_by_agent && !caller.read(cx).turn_is_the_persons() {
            return call.answer(Err(refuse(Refusal::new(
                Code::TooDeep,
                "an agent opened this session, so it opens another only when the person asks for it here: do the work here, or say in your reply what should be started",
            ))));
        }
        let root = call.root.to_string_lossy().into_owned();
        let project = self.session_list.read(cx).projects.resolve(Some(&root), None).map(|p| p.id.clone());
        let title = text(&call.params, "title").filter(|t| !t.trim().is_empty());
        let model = match text(&call.params, "model").map(|word| self.model_for(provider_id, &word, cx)).transpose() {
            Ok(model) => model,
            Err(refusal) => return call.answer(Err(refuse(refusal))),
        };
        // docs/90 5.7: an asked effort, checked as delegate's is.
        let effort = match text(&call.params, "effort") {
            None => None,
            Some(word) => match self.effort_for(provider_id, &word, cx) {
                Ok(effort) => baaz_core::projects::parse_effort(&effort),
                Err(refusal) => return call.answer(Err(refuse(refusal))),
            },
        };
        // Owner 2026-11-28: the new session runs the prompt at once, nested
        // under the session that opened it; only a draft the person asked
        // for waits unsent in its composer.
        let draft = call.params.get("draft").and_then(Value::as_bool).unwrap_or(false);
        let Some(mode) = push_guarded_mode(caller_provider, mode, provider_id, mode) else {
            return call.answer(Err(refuse(push_unguarded(provider_id))));
        };
        let opener = call.session.clone();
        let asked_at = now();
        if let Err(minutes) = self.registry.orchestra.opens.room(&opener, OPENS_AN_HOUR, asked_at) {
            return call.answer(Err(refuse(Refusal::new(
                Code::WrongState,
                format!("you opened {OPENS_AN_HOUR} sessions in the last hour, the most an agent may: do this one here, or ask the person to open it (there is room again in {minutes} min)"),
            ))));
        }
        self.registry.orchestra.opens.note(opener.clone(), asked_at);
        self.run_on_main(cx, move |this, window, cx| {
            this.open_worker(provider_id, model, mode, project, root, move |this, opened, cx| match opened {
                Ok(id) => {
                    if let Some(title) = title.clone() {
                        this.set_override(&id, |meta| meta.name = Some(title), cx);
                    }
                    this.registry.orchestra.agent_opened.insert(id.clone());
                    this.session_list.update(cx, |list, cx| list.set_worker_lead(&id, &opener, cx));
                    let (row, by, at) = (id.clone(), opener.clone(), baaz_core::clock::now_ms() as i64);
                    cx.background_spawn(async move {
                        crate::db::call(crate::db::path(), move |opened| {
                            if let Err(why) = baaz_core::db::opened::record(&opened.conn, &row, &by, at) {
                                crate::baaz_log!("orchestra: session_new {row} not recorded ({why})");
                            }
                        });
                    })
                    .detach();
                    let headline = format!("New session: {}", title.clone().unwrap_or_else(|| prompt.chars().take(48).collect()));
                    let state = if draft {
                        this.browser.update(cx, |browser, _| browser.hold_parcel_for(&id, crate::browser::Parcel::Text(prompt.clone())));
                        this.overlays.update(cx, |o, cx| o.toast_open(headline, "Your prompt waits in its composer, unsent.", &id, cx));
                        "opened under yours; the prompt waits in its composer, unsent, for the person to review and send"
                    } else {
                        // docs/90 11.9 (F-145, rule 35): the agent's words,
                        // so they go out under its session's name and draw
                        // as one origin row, never as the person's bubble.
                        let from = this.session_list.read(cx).sessions.iter().find(|row| row.id == opener).map(|row| row.label.clone()).unwrap_or_else(|| "another session".into());
                        let message = baaz_core::origin::from_session(&from, &opener, &prompt);
                        if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &id, cx) {
                            runtime.update(cx, |rt, cx| {
                                if effort.is_some() {
                                    rt.set_effort_for_agent(effort, cx);
                                }
                                rt.send_or_queue(message, cx);
                            });
                        }
                        this.overlays.update(cx, |o, cx| o.toast_open(headline, "Working on your prompt.", &id, cx));
                        "opened under yours and working on the prompt; the person sees it in the sidebar. Its result is not sent back to you (that is delegate)"
                    };
                    crate::baaz_log!("orchestra: session_new {id} for {opener} (draft {draft})");
                    // docs/90 6.10 (F-141): the link the transcript opens.
                    call.answer(Ok(json!({"session": id, "link": baaz_core::origin::session_link(&id), "state": state})));
                }
                Err(why) => {
                    this.registry.orchestra.opens.take_back(&opener, asked_at);
                    call.answer(Err(refuse(Refusal::new(Code::ProviderUnavailable, format!("the new session did not open: {why}")))))
                }
            }, window, cx);
        });
    }

    /// The models an agent may name for `id` (owner 2026-11-28: with
    /// none listed, an agent shelled out to `codex --help` for a minute to
    /// find one): Claude Code's known aliases; otherwise what an open
    /// session of that provider's catalog lists, else (Codex) the ids an
    /// earlier `model/list` read in this run named. Each `{id, name,
    /// default}`; empty when nothing has been read yet.
    fn models_for(&self, id: crate::providers::ProviderId, cx: &gpui::App) -> Vec<Value> {
        if id.as_str() == "claude-code" {
            return baaz_core::providers::claude_code_models().iter().map(|m| json!({"id": m.id})).collect();
        }
        let mut seen = std::collections::HashSet::new();
        let mut rows: Vec<Value> = self
            .registry
            .live(self.active.as_ref())
            .iter()
            .map(|view| view.read(cx).rt(cx))
            .filter(|rt| rt.provider_kind() == id)
            .flat_map(|rt| rt.listed_models())
            .filter(|(model, _, _)| seen.insert(model.clone()))
            .map(|(model, name, default)| json!({"id": model, "name": name, "default": default}))
            .collect();
        if rows.is_empty() && id == crate::providers::ProviderId::Codex {
            rows = crate::providers::codex_cached_model_ids().into_iter().map(|model| json!({"id": model})).collect();
        }
        rows
    }

    /// The effort levels an agent may name for `id`: what an open session
    /// of that provider offers for its model now (the composer's own
    /// list), across every such session; empty when none is open (then the
    /// provider itself checks the word).
    fn efforts_for(&self, id: crate::providers::ProviderId, cx: &gpui::App) -> Vec<String> {
        let mut levels: Vec<aui_protocol::ReasoningEffort> = Vec::new();
        for view in self.registry.live(self.active.as_ref()) {
            let rt = view.read(cx).rt(cx);
            if rt.provider_kind() != id {
                continue;
            }
            for level in rt.agent_effort_levels() {
                if !levels.contains(&level) {
                    levels.push(level);
                }
            }
        }
        levels.sort_by_key(|level| *level as u8);
        levels.into_iter().filter_map(|level| baaz_core::projects::effort_string(Some(level))).collect()
    }

    /// docs/90 5.7 (F-070): `word` as an effort `id` takes: a level the
    /// provider lists (when an open session has listed them), else any
    /// level Baaz knows. Its stored spelling.
    fn effort_for(&self, id: crate::providers::ProviderId, word: &str, cx: &gpui::App) -> Result<String, Refusal> {
        check_effort(id.label(), word, &self.efforts_for(id, cx))
    }

    /// F-340: `word` as a model id of `id` ([`check_model`]). Claude Code
    /// takes ids its aliases do not list, so a word it does not know passes.
    fn model_for(&self, id: crate::providers::ProviderId, word: &str, cx: &gpui::App) -> Result<String, Refusal> {
        let listed: Vec<(String, String)> = self
            .models_for(id, cx)
            .iter()
            .filter_map(|row| {
                let id = row["id"].as_str()?;
                Some((id.to_owned(), row["name"].as_str().unwrap_or(id).to_owned()))
            })
            .collect();
        check_model(id.label(), word, &listed).or_else(|refusal| if id == crate::providers::ProviderId::ClaudeCode { Ok(word.to_owned()) } else { Err(refusal) })
    }

    /// `agents_available`: per provider, whether it can take a task now.
    fn agents_available(&self, cx: &mut Context<Self>) -> Value {
        use baaz_core::provider_status::{Auth, Installed};
        let statuses = self.provider_statuses(cx).to_vec();
        let agents: Vec<Value> = crate::providers::ProviderId::all()
            .into_iter()
            .map(|id| {
                let status = statuses.iter().find(|s| s.provider == id);
                let installed = status.is_some_and(|s| matches!(s.installed, Installed::Yes { .. }));
                let signed_in = status.is_some_and(|s| matches!(s.auth, Auth::SignedIn { .. }));
                let billing = status.map(|s| s.auth.billing_mode());
                let enabled = baaz_core::provider_status::provider_enabled(id);
                let models = self.models_for(id, cx);
                let efforts = self.efforts_for(id, cx);
                json!({
                    "provider": id.as_str(),
                    "name": id.label(),
                    "ready": installed && signed_in && enabled,
                    "signed_in": signed_in,
                    "billing": billing.map(|b| format!("{b:?}").to_lowercase()),
                    "models": if models.is_empty() { json!("not read yet: omit model for the provider's default") } else { json!(models) },
                    "steers": baaz_core::providers::capability_state(id, provider::Capability::SteerTurn).allows_attempt(),
                    "efforts": if efforts.is_empty() { json!("not read yet: name one (low, medium, high, xhigh …) and the provider checks it, or omit for its default") } else { json!(efforts) },
                })
            })
            .collect();
        json!({"agents": agents, "limits": {"depth": core::MAX_DEPTH, "writers": core::MAX_WRITERS, "sessions_an_hour": OPENS_AN_HOUR, "messages_an_hour": MESSAGES_AN_HOUR, "budget": {"tokens": Budget::default().tokens, "minutes": Budget::default().minutes}}})
    }

    /// `delegate`: make the task, then start its worker (or leave it
    /// waiting on its `after` links).
    fn delegate_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let params = call.params.clone();
        // docs/90 6.7: a long brief comes as a file the lead wrote.
        let prompt = match words_or_brief_file(&params, "task", &call.root) {
            Ok(Some(prompt)) => Some(prompt),
            Ok(None) => text(&params, "prompt"),
            Err(refusal) => return call.answer(Err(refuse(refusal))),
        };
        let Some(prompt) = prompt else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "say what the worker should do (task, or brief_file for a long brief)"))));
        };
        let role = match Role::parse(text(&params, "role").as_deref()) {
            Ok(role) => role,
            Err(r) => return call.answer(Err(refuse(r))),
        };
        let provider = text(&params, "provider").unwrap_or_else(|| "claude-code".into());
        let Some(provider_id) = crate::providers::ProviderId::parse_known(&provider) else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, format!("unknown provider `{provider}` (agents_available lists them)")))));
        };
        // A reviewer or helper must run Read-only; a provider with no
        // Read-only mode (ACP) cannot hold it (rule 13).
        if !role.writes() && !provider_id.descriptor().modes.iter().any(|m| m.id == aui_protocol::PermissionMode::DenyUnmatched) {
            return call.answer(Err(refuse(Refusal::new(Code::ProviderUnavailable, format!("{} has no Read-only mode, so it cannot review; pick another provider", provider_id.label())))));
        }
        // docs/90 5.7 (F-085): a reviewer's or helper's scope is the files it
        // should look at, moved into its brief. It runs Read-only, so only a
        // path that is not there — a file it would have to write (Gate 14's
        // live run: the reviewer was asked to save review.json) — is
        // refused; its findings travel in its report, which a chained task
        // receives as an input.
        let root_dir = call.root.clone();
        let mut inputs = texts(&params, "inputs");
        let mut scope = texts(&params, "scope");
        if !role.writes() && !scope.is_empty() {
            let absent: Vec<&String> = scope.iter().filter(|path| !root_dir.join(path.trim_end_matches(['*', '/'])).exists()).collect();
            if !absent.is_empty() {
                let names = absent.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(", ");
                return call.answer(Err(refuse(Refusal::new(
                    Code::BadArgument,
                    format!("a reviewer or helper reads and writes no file, and {names} is not there to read: its findings come back in its report, and a task chained after it gets that report as an input. Name only files to look at in scope, or make it a writer"),
                ))));
            }
            inputs.push(format!("Look at: {}", scope.join(", ")));
            scope.clear();
        }
        // docs/90 5.7 (F-070): the effort asked for, checked against what the
        // provider offers, set on the worker before its first send.
        let effort = match text(&params, "effort") {
            None => None,
            Some(word) => match self.effort_for(provider_id, &word, cx) {
                Ok(effort) => Some(effort),
                Err(refusal) => return call.answer(Err(refuse(refusal))),
            },
        };
        let model = match text(&params, "model").map(|word| self.model_for(provider_id, &word, cx)).transpose() {
            Ok(model) => model,
            Err(refusal) => return call.answer(Err(refuse(refusal))),
        };
        let Some(lead) = self.registry.find_runtime(self.active.as_ref(), &call.session, cx) else {
            return call.answer(Err(refuse(Refusal::new(Code::NotFound, "this session is not open in Baaz"))));
        };
        let (lead_provider, lead_mode) = {
            let rt = lead.read(cx);
            (rt.provider_kind().as_str().to_owned(), rt.mode())
        };
        let criteria: Vec<Criterion> = texts(&params, "criteria").into_iter().map(|text| Criterion { proof: proof_for(&text), text }).collect();
        let asked = Budget {
            tokens: params.pointer("/budget/tokens").and_then(Value::as_u64).unwrap_or(Budget::default().tokens),
            minutes: params.pointer("/budget/minutes").and_then(Value::as_u64).map(|m| u32::try_from(m).unwrap_or(u32::MAX)).unwrap_or(Budget::default().minutes),
        };
        // docs/90 12.3: at most a goal's own ceiling on that billing.
        let billing = self.provider_statuses(cx).iter().find(|status| status.provider == provider_id).map(|status| status.auth.billing_mode()).unwrap_or_default();
        let budget = asked.within(baaz_core::goals::limits_for(billing));
        let caller = call.session.clone();
        let root = call.root.to_string_lossy().into_owned();
        let task = Task {
            id: format!("task-{}", uuid::Uuid::new_v4().simple()),
            lead_session: caller.clone(),
            lead_provider,
            worker_session: None,
            provider: provider_id.as_str().to_owned(),
            model,
            parent: None,
            depth: 1,
            role,
            worktree: None,
            status: Status::Queued,
            title: text(&params, "title").unwrap_or_else(|| prompt.chars().take(60).collect()),
            prompt,
            inputs,
            criteria,
            check: text(&params, "check"),
            scope,
            verdict: None,
            report: None,
            budget,
            used_tokens: 0,
            generation: 0,
            after: texts(&params, "after"),
            watched: false,
            past_workers: Vec::new(),
            base: None,
            fixups: 0,
            stall: None,
            prodded: None,
            effort: effort.clone(),
            created_at: now(),
            updated_at: now(),
            started_at: None,
        };
        let Some(mode) = worker_mode(&task, lead_mode) else {
            return call.answer(Err(refuse(push_unguarded(provider_id))));
        };
        // docs/90 12.9: Baaz runs a writer's check itself.
        let agreed = self.agree_check(&call.session, &call.root, task.check.clone().filter(|_| role.writes()), cx);
        cx.spawn(async move |this, cx| {
            if let Err(why) = agreed.await {
                return call.answer(Err(refuse(Refusal::new(Code::WrongState, why))));
            }
            // Off the UI thread: the limits read every task.
            let made = cx
                .background_spawn(async move {
                    with_db(move |conn| -> Result<Task, Refusal> {
                        let all = crate::db::tasks::load_all(conn).map_err(|e| Refusal::new(Code::WrongState, e.to_string()))?;
                        let mut task = task;
                        let parent = all.iter().find(|t| t.worker_session.as_deref() == Some(caller.as_str()) && !t.status.settled());
                        task.depth = core::child_depth(parent)?;
                        task.parent = parent.map(|p| p.id.clone());
                        if let Some(missing) = task.after.iter().find(|id| !all.iter().any(|t| &t.id == *id)) {
                            return Err(Refusal::new(Code::NotFound, format!("no task {missing} to wait for")));
                        }
                        if !task.after.is_empty() && !task.ready(&all) {
                            task.status = Status::Waiting;
                        } else {
                            core::room_for(task.role, &all)?;
                        }
                        let effect = (task.status == Status::Queued).then_some(Effect::Start { generation: 0 });
                        crate::db::tasks::save_with(conn, &task, effect.as_ref()).map_err(|e| Refusal::new(Code::WrongState, e.to_string()))?;
                        Ok(task)
                    })
                    .unwrap_or_else(|| Err(Refusal::new(Code::WrongState, "Baaz's database is not open")))
                })
                .await;
            let task = match made {
                Ok(task) => task,
                Err(refusal) => return call.answer(Err(refuse(refusal))),
            };
            let mut answer = json!({"task": task.id, "status": task.status.as_str(), "role": task.role.as_str(), "provider": task.provider,
                "note": if task.status == Status::Waiting { "waits for its after tasks; starts by itself" } else { "starting; task_status shows it, and you are woken when your tasks settle" }});
            if let Some(effort) = &task.effort {
                answer["effort"] = json!(effort);
            }
            if params.get("budget").is_some() && task.budget != asked {
                answer["budget"] = json!({"tokens": task.budget.tokens, "minutes": task.budget.minutes, "note": "the most a task may use here; less than you asked for"});
            }
            if task.status == Status::Queued {
                // Answered once the worker is placed, so the answer says what
                // of this folder's uncommitted work it carries (docs/90 5.1).
                let _ = this.update(cx, |this, cx| this.start_worker_answering(task, mode, root, Some((call, answer)), cx));
            } else {
                call.answer(Ok(answer));
            }
        })
        .detach();
    }

    /// Carry out a task's start (docs/85 14.2, 14.3): place its worker —
    /// a writer in a worktree of its own (made off the UI thread), a reviewer
    /// in the writer's — then open it in the background, send it the task,
    /// mark it running.
    pub(crate) fn start_worker(&mut self, task: Task, mode: aui_protocol::PermissionMode, root: String, cx: &mut Context<Self>) {
        self.start_worker_answering(task, mode, root, None, cx);
    }

    /// [`Self::start_worker`], answering `delegate`'s call (with its prepared
    /// answer) once the worker is placed: a writer's worktree adds what of
    /// the lead's uncommitted work it carries and what it left out.
    fn start_worker_answering(&mut self, task: Task, mode: aui_protocol::PermissionMode, root: String, pending: Option<(PaneCall, Value)>, cx: &mut Context<Self>) {
        let Some(provider_id) = crate::providers::ProviderId::parse_known(&task.provider) else {
            if let Some((call, answer)) = pending {
                call.answer(Ok(answer));
            }
            return;
        };
        let project = self.session_list.read(cx).projects.resolve(Some(&root), None).map(|p| p.id.clone());
        let prefix = crate::layout::Layout::get(cx).worktree_branch_prefix();
        let isolated = crate::runtime::state_isolated();
        let model = task.model.clone();
        cx.spawn(async move |this, cx| {
            let (project_bg, root_bg) = (project.clone(), root.clone());
            let placed = cx
                .background_spawn(async move {
                    let all = with_db(|conn| crate::db::tasks::load_all(conn).unwrap_or_default()).unwrap_or_default();
                    let mut task = task;
                    match core::place_for(&task, &all, &root_bg) {
                        core::Place::Folder(folder) => (task, folder, None, None),
                        core::Place::NewWorktree if isolated || !baaz_core::worktrees::in_git_repository(std::path::Path::new(&root_bg)) => {
                            // No git (or a capture): the writer shares the
                            // root, and its verdict will say so.
                            crate::baaz_log!("orchestra: {} works in the root (no worktree here)", task.id);
                            (task, root_bg, None, None)
                        }
                        core::Place::NewWorktree => match cut_writer_worktree(&mut task, &crate::store::support_dir(), std::path::Path::new(&root_bg), project_bg.as_deref(), &prefix) {
                            Ok((worktree, carried)) => {
                                let saved = task.clone();
                                with_db(move |conn| crate::db::tasks::save(conn, &saved));
                                let folder = worktree.path.to_string_lossy().into_owned();
                                (task, folder, Some(worktree), Some(carried))
                            }
                            Err(why) => {
                                crate::baaz_log!("orchestra: no worktree for {} ({why}); it works in the root", task.id);
                                (task, root_bg, None, None)
                            }
                        },
                    }
                })
                .await;
            let (task, workspace, worktree, carried) = placed;
            if let Some((call, mut answer)) = pending {
                if let (Some(carried), Some(object)) = (carried, answer.as_object_mut()) {
                    object.insert("worktree".into(), carried);
                }
                call.answer(Ok(answer));
            }
            let _ = this.update(cx, move |this, cx| {
                if let Some(worktree) = worktree {
                    this.run_worktree_setup_for(worktree, cx);
                }
                this.run_on_main(cx, move |this, window, cx| {
                    this.open_worker(provider_id, model, mode, project, workspace, move |this, opened, cx| this.worker_opened(task, opened, cx), window, cx);
                });
            });
        })
        .detach();
    }

    fn worker_opened(&mut self, mut task: Task, opened: Result<String, String>, cx: &mut Context<Self>) {
        let session = match opened {
            Ok(session) => session,
            Err(why) => {
                crate::baaz_log!("orchestra: worker for {} did not open ({why})", task.id);
                let _ = task.move_to(Status::NeedsYou, now());
                task.verdict = Some(json!({"needs_you": format!("the worker did not start: {why}")}));
                let lead = task.lead_session.clone();
                cx.background_spawn(async move {
                    with_db(move |conn| crate::db::tasks::save_with(conn, &task, Some(&Effect::WakeLead { lead_session: lead })));
                })
                .detach();
                return;
            }
        };
        self.registry.orchestra.workers.insert(session.clone(), task.id.clone());
        self.registry.orchestra.agent_opened.insert(session.clone());
        let lead = task.lead_session.clone();
        self.session_list.update(cx, |list, cx| list.set_worker_lead(&session, &lead, cx));
        // docs/90 2.8: its browser readers fall back to its lead's page.
        self.terminal_service.set_worker_lead(&session, Some(&lead));
        task.worker_session = Some(session.clone());
        let _ = task.move_to(Status::Running, now());
        // docs/90 5.4: the brief is the lead's, drawn as "From your lead".
        let prompt = baaz_core::origin::lead_brief(&task.lead_session, &core::worker_prompt(&task));
        let lead_for_block = task.lead_session.clone();
        let effort = task.effort.as_deref().and_then(baaz_core::projects::parse_effort);
        if let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), &session, cx) {
            runtime.update(cx, |rt, cx| {
                // docs/90 5.7: the asked effort rides the first send.
                if effort.is_some() {
                    rt.set_effort_for_agent(effort, cx);
                }
                rt.send_or_queue(prompt, cx);
            });
        }
        cx.background_spawn(async move {
            with_db(move |conn| {
                let _ = crate::db::tasks::save(conn, &task);
                if let Ok(pending) = crate::db::tasks::pending(conn) {
                    for item in pending.iter().filter(|i| i.task_id == task.id && matches!(i.effect, Effect::Start { .. })) {
                        let _ = crate::db::tasks::mark_done(conn, item.id);
                    }
                }
            });
        })
        .detach();
        self.refresh_workers(&lead_for_block, cx);
    }

    /// `task_status`: the lead's tasks (or one), each short, with what its
    /// worker is doing now.
    fn task_status_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let lead = call.session.clone();
        let one = text(&call.params, "task");
        cx.spawn(async move |this, cx| {
            let tasks = cx.background_spawn(async move { with_db(move |conn| crate::db::tasks::for_lead(conn, &lead).unwrap_or_default()).unwrap_or_default() }).await;
            let tasks: Vec<Task> = tasks.into_iter().filter(|t| one.as_ref().is_none_or(|id| &t.id == id)).collect();
            if let Some(id) = &one {
                if tasks.is_empty() {
                    return call.answer(Err(refuse(Refusal::new(Code::NotFound, format!("no task {id} of yours")))));
                }
            }
            let rows = this
                .update(cx, |this, cx| {
                    tasks.iter().map(|t| task_summary(t, this.worker_line(t, cx).as_deref())).collect::<Vec<_>>()
                })
                .unwrap_or_default();
            call.answer(Ok(json!({"tasks": rows})));
            // docs/90 1.8: the lead has read what ended; those workers let go.
            let _ = this.update(cx, |this, cx| this.release_ended_workers(&tasks, cx));
        })
        .detach();
    }

    /// What a task's worker shows now: starting (no output yet: a slow
    /// lane is still opening, F-112), working, idle, waiting on the person.
    fn worker_line(&self, task: &Task, cx: &gpui::App) -> Option<String> {
        let session = task.worker_session.as_deref()?;
        let runtime = self.registry.find_runtime(self.active.as_ref(), session, cx)?;
        let rt = runtime.read(cx);
        Some(match worker_live(rt) {
            WorkerLive::Starting => "starting: no output yet (a lane can take a minute to open); task_wait waits for it".into(),
            WorkerLive::Working => "working".into(),
            WorkerLive::Idle => "idle".into(),
        })
    }

    /// docs/90 5.6: the sessions `leads` were archived; their ended tasks'
    /// worktrees go (branches kept) — [`archive_lead_task_worktrees`], off
    /// the UI thread.
    pub(crate) fn archive_task_worktrees_of(&mut self, leads: Vec<String>, cx: &mut Context<Self>) {
        cx.background_spawn(async move {
            let tasks = with_db(move |conn| leads.iter().flat_map(|lead| crate::db::tasks::for_lead(conn, lead).unwrap_or_default()).collect::<Vec<_>>()).unwrap_or_default();
            archive_lead_task_worktrees(&crate::store::support_dir(), &tasks);
        })
        .detach();
    }

    /// `task_stop`: stop the worker's turn; the task is stopped.
    fn task_stop_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let Some(id) = text(&call.params, "task") else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the task"))));
        };
        let lead = call.session.clone();
        cx.spawn(async move |this, cx| {
            let stopped = cx
                .background_spawn(async move {
                    with_db(move |conn| -> Result<Task, Refusal> {
                        let mut task = crate::db::tasks::load(conn, &id).ok().flatten().ok_or_else(|| Refusal::new(Code::NotFound, format!("no task {id}")))?;
                        if task.lead_session != lead {
                            return Err(Refusal::new(Code::NotYours, format!("task {id} is another session's")));
                        }
                        task.move_to(Status::Stopped, now())?;
                        crate::db::tasks::save_with(conn, &task, Some(&Effect::Stop)).map_err(|e| Refusal::new(Code::WrongState, e.to_string()))?;
                        Ok(task)
                    })
                    .unwrap_or_else(|| Err(Refusal::new(Code::WrongState, "Baaz's database is not open")))
                })
                .await;
            match stopped {
                Ok(task) => {
                    let _ = this.update(cx, |this, cx| {
                        this.withdraw_task_cards(&task, cx);
                        this.refresh_workers(&task.lead_session, cx);
                        if let Some(runtime) = task.worker_session.as_deref().and_then(|s| this.registry.find_runtime(this.active.as_ref(), s, cx)) {
                            runtime.update(cx, |rt, cx| rt.interrupt(cx));
                        }
                    });
                    call.answer(Ok(json!({"task": task.id, "status": "stopped"})));
                    // docs/90 5.6: once the interrupt has landed, an unused
                    // worktree goes (one with commits waits for the lead's
                    // archive).
                    cx.background_executor().timer(STOP_SETTLE).await;
                    cx.background_spawn(async move { release_task_worktree(&crate::store::support_dir(), &task) }).await;
                }
                Err(refusal) => call.answer(Err(refuse(refusal))),
            }
        })
        .detach();
    }
}

impl Harness {
    /// `session_send`: [`Self::deliver_from`], after opening the receiver in
    /// the background when it is in the sidebar but has not been opened
    /// since Baaz started (docs/90 11.8, F-144): what the person's own send
    /// to it would do. Nothing on screen changes.
    ///
    /// docs/90 12.3 (A-03): at most [`MESSAGES_AN_HOUR`] from one session to
    /// another, so two agents answering each other stop; and one the caller
    /// may not wake by itself ([`Self::why_ask_to_wake`]) waits on the
    /// person's card in the caller's session.
    fn session_send_call(&mut self, call: PaneCall, to: String, words: String, cx: &mut Context<Self>) {
        if call.session == to {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "that is this session"))));
        }
        let list = self.session_list.read(cx);
        let listed = list.sessions.iter().any(|row| row.id == to) || list.provider_sessions.contains_key(&to);
        let open = self.registry.find_runtime(self.active.as_ref(), &to, cx).is_some();
        if !open && (!listed || list.kept_out(&to)) {
            return call.answer(Err(refuse(Refusal::new(Code::NotFound, format!("session {to} is not in Baaz's sidebar (session_list says which are)")))));
        }
        if let Err(full) = self.room_to_wake(&call.session, &to) {
            return call.answer(Err(full));
        }
        let Some(WakeAsk { mode, away, why }) = self.why_ask_to_wake(&call.session, &call.root, &to, cx) else {
            return self.send_between(call, to, words, cx);
        };
        let Some(caller) = self.registry.find_runtime(self.active.as_ref(), &call.session, cx) else {
            return call.answer(Err(refuse(Refusal::new(Code::NotFound, "your session is not open in Baaz"))));
        };
        let title = self.shown_title(&to, cx);
        let (tx, rx) = futures::channel::oneshot::channel();
        let reply: crate::terminal::service::AskReply = Box::new(move |answer| drop(tx.send(answer)));
        let allows = crate::session::own_ask::Allowed::Message { to: to.clone(), mode, away };
        caller.update(cx, |rt, cx| rt.ask_message(allows, &title, why, &words, reply, cx));
        cx.spawn(async move |this, cx| {
            match rx.await.unwrap_or_else(|_| Err("your session closed before the person answered: nothing was sent".to_owned())) {
                Err(why) => call.answer(Err(refuse(Refusal::new(Code::MorePermitted, why)))),
                Ok(()) => drop(this.update(cx, |this, cx| this.send_between(call, to, words, cx))),
            }
        })
        .detach();
    }

    /// Deliver a `session_send`, opening the receiver first where it is not
    /// open, and count it.
    fn send_between(&mut self, call: PaneCall, to: String, words: String, cx: &mut Context<Self>) {
        let deliver = move |this: &mut Self, opened: Result<String, String>, cx: &mut Context<Self>| {
            let outcome = match opened {
                // Others may have come while it opened, or the card waited.
                Ok(id) => this.room_to_wake(&call.session, &id).and_then(|()| this.deliver_from(&call.session, &id, &words, cx)).inspect(|_| {
                    this.registry.orchestra.wakes.note((call.session.clone(), id.clone()), now());
                }),
                Err(why) => Err(refuse(Refusal::new(Code::WrongState, format!("that session could not be opened, so nothing was delivered: {why}")))),
            };
            call.answer(outcome);
        };
        if self.registry.find_runtime(self.active.as_ref(), &to, cx).is_some() {
            return deliver(self, Ok(to), cx);
        }
        self.open_in_background(&to, deliver, cx);
    }

    /// docs/90 12.3: whether `from`'s agent may still wake `to` this hour.
    fn room_to_wake(&self, from: &str, to: &str) -> Result<(), String> {
        self.registry.orchestra.wakes.room(&(from.to_owned(), to.to_owned()), MESSAGES_AN_HOUR, now()).map_err(|minutes| {
            refuse(Refusal::new(
                Code::WrongState,
                format!("that session has been woken from yours {MESSAGES_AN_HOUR} times in the last hour, the most one agent may wake another: end your turn and tell the person where this stands (there is room again in {minutes} min)"),
            ))
        })
    }

    /// docs/90 12.3: why the person decides before `from`'s agent wakes
    /// `to`: it may do more than `from` may, or it is another project's. `None` when neither, and for a sender in
    /// Full access, which asks nothing anywhere.
    fn why_ask_to_wake(&self, from: &str, root: &std::path::Path, to: &str, cx: &gpui::App) -> Option<WakeAsk> {
        let list = self.session_list.read(cx);
        let own_mode = self.registry.find_runtime(self.active.as_ref(), from, cx).map_or(aui_protocol::PermissionMode::DenyUnmatched, |rt| rt.read(cx).mode());
        if own_mode == aui_protocol::PermissionMode::AllowAll {
            return None;
        }
        let meta_project = |id: &str| list.overrides.get(id).and_then(|meta| meta.project.clone());
        let record = list.provider_sessions.get(to);
        let (folder, mode) = match self.registry.find_runtime(self.active.as_ref(), to, cx) {
            Some(runtime) => {
                let rt = runtime.read(cx);
                (Some(rt.workspace_path().to_owned()), rt.mode())
            }
            // The mode a background open would give it.
            None => {
                let folder = record.and_then(|record| record.workspace.clone());
                let provider = record.and_then(|record| ProviderId::parse_known(&record.provider));
                let mode = provider.map(|provider| self.kept_mode(to, provider, folder.as_deref(), meta_project(to).as_deref(), cx));
                (folder, mode.unwrap_or(aui_protocol::PermissionMode::AllowAll))
            }
        };
        let project = |id: &str, folder: Option<&str>| {
            let row = list.sessions.iter().find(|row| row.id == id).and_then(|row| row.project.clone());
            row.or_else(|| {
                // A worktree is its project's.
                let home = folder.filter(|folder| Self::in_worktree(folder)).and_then(|folder| baaz_core::worktrees::by_path(&crate::store::support_dir(), std::path::Path::new(folder)));
                let home = home.map(|worktree| worktree.project_root.to_string_lossy().into_owned());
                list.projects.resolve(home.as_deref().or(folder), meta_project(id).as_deref()).map(|project| project.id.clone())
            })
        };
        let root = root.to_string_lossy();
        let (ours, theirs) = (project(from, Some(&root)), project(to, folder.as_deref()));
        let same = if ours.is_none() && theirs.is_none() { folder.as_deref() == Some(&*root) } else { ours == theirs };
        let why = match (core::permission_rank(mode) > core::permission_rank(own_mode), same) {
            (true, _) => format!("That session is in {}, this one in {}: it can do things this one would have to ask you about.", mode_word(mode), mode_word(own_mode)),
            (false, false) => "That session is in another project: the message starts work there.".to_owned(),
            (false, true) => return None,
        };
        Some(WakeAsk { mode, away: !same, why })
    }

    /// Open a listed session without showing it; `then` hears its live id.
    /// Refused for one the person's own click is opening right now.
    fn open_in_background(&mut self, session: &str, then: impl FnOnce(&mut Self, Result<String, String>, &mut Context<Self>) + 'static, cx: &mut Context<Self>) {
        if let Some(waiting) = self.registry.orchestra.opening.get_mut(session) {
            waiting.push(Box::new(then));
            return;
        }
        if self.pending_switch_dest(cx).as_deref() == Some(session) {
            return then(self, Err("it is opening on screen right now; send again in a moment".to_owned()), cx);
        }
        self.adopt_listed_record(session, cx);
        let record = self.session_list.read(cx).provider_sessions.get(session).cloned();
        let Some((record, provider)) = record.and_then(|record| ProviderId::parse_known(&record.provider).map(|id| (record, id))) else {
            return then(self, Err(format!("Baaz has no record of session {session}")), cx);
        };
        let project = self.session_list.read(cx).overrides.get(session).and_then(|meta| meta.project.clone());
        let mode = self.kept_mode(session, provider, record.workspace.as_deref(), project.as_deref(), cx);
        crate::baaz_log!("orchestra: {session} is not open; opening it in the background for a message");
        self.registry.orchestra.opening.insert(session.to_owned(), vec![Box::new(then)]);
        let session = session.to_owned();
        self.run_on_main(cx, move |this, window, cx| {
            let wanted = session.clone();
            this.reopen_worker(&wanted, mode, move |this, opened, cx| {
                // A provider that pages its history (Muse) resumes without
                // it: it pages in now, for the person's next look.
                if let Ok(id) = &opened {
                    if provider.has(provider::ProviderTrait::PagesHistory) {
                        if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), id, cx) {
                            runtime.update(cx, |rt, cx| rt.backfill_lane(cx));
                        }
                    }
                }
                for then in this.registry.orchestra.opening.remove(&session).unwrap_or_default() {
                    then(this, opened.clone(), cx);
                }
            }, window, cx);
        });
    }

    /// The person selected a session a message is opening right now: it is
    /// shown when that open lands, never opened a second time. Whether one
    /// was.
    pub(crate) fn show_when_opened(&mut self, session: &str, quiet: bool) -> bool {
        let Some(waiting) = self.registry.orchestra.opening.get_mut(session) else { return false };
        waiting.push(Box::new(move |this, opened, cx| {
            if let Ok(id) = opened {
                this.run_on_main(cx, move |this, window, cx| if quiet { this.resume_quiet(id, window, cx) } else { this.resume(id, window, cx) });
            }
        }));
        true
    }

    /// Deliver `words` from the session `from` to the session `to`, marked
    /// as an agent's (it carries no approval): steered into a running turn
    /// where the provider steers, queued behind it where it doesn't, a new
    /// turn on an idle session. Only a session open in Baaz. To one of
    /// `from`'s own task workers it reads as from its lead, a revision of
    /// its task (docs/90 5.3, F-077); to anyone else as another session's.
    pub(crate) fn deliver_from(&mut self, from: &str, to: &str, words: &str, cx: &mut Context<Self>) -> Result<Value, String> {
        if from == to {
            return Err(refuse(Refusal::new(Code::BadArgument, "that is this session")));
        }
        let runtime = self
            .registry
            .find_runtime(self.active.as_ref(), to, cx)
            .ok_or_else(|| refuse(Refusal::new(Code::NotFound, format!("session {to} is not open in Baaz"))))?;
        let list = self.session_list.read(cx);
        let own_worker = self.registry.orchestra.workers.contains_key(to) && list.worker_leads.get(to).map(String::as_str) == Some(from);
        let title = list.sessions.iter().find(|row| row.id == from).map(|row| row.label.clone()).unwrap_or_else(|| "another session".into());
        let message = if own_worker {
            baaz_core::origin::from_lead(from, words)
        } else {
            baaz_core::origin::from_session(&title, from, words)
        };
        // docs/90 6.2: the loop guard — an identical repeat, or a 51st
        // message waiting, is refused rather than sent.
        self.registry.orchestra.inbox.admit(from, to, words).map_err(refuse)?;
        // The receiving row's mark, unless the person is reading it now:
        // the transcript draws 5.4's row there either way.
        if !own_worker && !self.reading_at_end(to, cx) {
            let mark = format!("{}{title} · {}", crate::sidebar::MESSAGE_MARK, baaz_core::origin::first_line(words));
            self.session_list.update(cx, |list, cx| list.set_message_mark(to, Some(mark), cx));
        }
        let (running, busy, steers) = {
            let rt = runtime.read(cx);
            (rt.turn_running(), rt.is_sending(), baaz_core::providers::capability_state(rt.provider_kind(), provider::Capability::SteerTurn).allows_attempt())
        };
        // A steer needs a turn the server has accepted; one still being
        // submitted (or a provider that does not steer) queues behind.
        let steer = running && steers;
        let how = match (steer, busy) {
            (true, _) => "steered into its running turn",
            (false, true) => "queued for the end of its turn",
            (false, false) => "sent; it starts a turn",
        };
        runtime.update(cx, |rt, cx| if steer { rt.steer_text(message, cx) } else { rt.send_or_queue(message, cx) });
        Ok(json!({"delivered": how, "session": to}))
    }

    /// docs/90 6.2: `session` finished a turn — the messages that waited on
    /// it have been read, so the throttle lets the same words through again
    /// — and whoever watched it is told (6.3). Every provider's lane comes
    /// through here (`ProviderTurnFinished`).
    pub(crate) fn session_turn_settled(&mut self, session: &str, cx: &mut Context<Self>) {
        self.registry.orchestra.inbox.settled(session);
        self.notify_watchers(session, "finished", cx);
    }

    /// docs/90 6.3: `session_watch` with `notify` — `caller` is told once
    /// when each of `sessions` next finishes a turn or is closed, and is
    /// woken by it, on any provider; nothing is sent to the watched session.
    /// Its row says who asked. Refused for the caller itself and for a
    /// session Baaz has not opened (nothing there can finish).
    fn watch_for_notice(&mut self, caller: &str, sessions: &[String], cx: &mut Context<Self>) -> Result<Value, String> {
        let mut rows = Vec::new();
        for session in sessions {
            if session == caller {
                return Err(refuse(Refusal::new(Code::BadArgument, "a session cannot watch itself")));
            }
            let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), session, cx) else {
                return Err(refuse(Refusal::new(Code::NotFound, format!("session {session} is not open in Baaz, so it cannot finish a turn (session_list says which are open)"))));
            };
            // docs/90 12.3: a notice wakes the watcher, so two sessions
            // watching each other stop too.
            self.room_to_wake(session, caller)?;
            let working = runtime.read(cx).working();
            rows.push((session.clone(), self.shown_title(session, cx), working));
        }
        let at = now();
        let asker = self.shown_title(caller, cx);
        for (session, _, _) in &rows {
            self.registry.orchestra.watches.add(session, caller, at);
            let mark = format!("{asker} asked to be told when this finishes");
            self.session_list.update(cx, |list, cx| list.set_message_mark(session, Some(mark), cx));
        }
        crate::baaz_log!("orchestra: {caller} watches {} for a notice", sessions.join(", "));
        let watching: Vec<Value> = rows
            .iter()
            .map(|(session, title, working)| json!({"session": session, "title": title, "state": if *working { "working" } else { "idle: you are told when its next turn ends" }}))
            .collect();
        Ok(json!({"watching": watching, "notify": "one message each, when it next finishes a turn or is closed; it wakes you. End your turn now; do not poll. Expires in 12 hours."}))
    }

    /// The name the person sees for `session`.
    fn shown_title(&self, session: &str, cx: &gpui::App) -> String {
        self.session_list.read(cx).sessions.iter().find(|row| row.id == session).map(|row| row.label.clone()).unwrap_or_else(|| "another session".into())
    }

    /// docs/90 6.3: tell `session`'s watchers it `ended` ("finished",
    /// "was closed"), each once, as Baaz's own message that wakes them.
    fn notify_watchers(&mut self, session: &str, ended: &str, cx: &mut Context<Self>) {
        let watchers = self.registry.orchestra.watches.take(session, now());
        if watchers.is_empty() {
            return;
        }
        let title = self.shown_title(session, cx);
        let line = self
            .registry
            .find_runtime(self.active.as_ref(), session, cx)
            .and_then(|rt| rt.read(cx).last_assistant_text())
            .and_then(|text| crate::byline::excerpt_line(&text))
            .filter(|line| !line.trim().is_empty());
        let time = baaz_core::clock::now_local().format("%H:%M").to_string();
        let mut notice = format!("{title} {ended} · {time}");
        if let Some(line) = line {
            notice.push_str(&format!(" · {line}"));
        }
        notice.push_str(&format!(" (session {session}; session_read reads it)"));
        for watcher in watchers {
            match self.registry.find_runtime(self.active.as_ref(), &watcher, cx) {
                Some(runtime) => {
                    self.registry.orchestra.wakes.note((session.to_owned(), watcher.clone()), now());
                    runtime.update(cx, |rt, cx| rt.send_or_queue(baaz_core::origin::from_baaz(&notice), cx))
                }
                None => crate::baaz_log!("orchestra: {watcher} is not open; {title} {ended} unsaid"),
            }
        }
    }

    /// docs/90 6.2: `sessions` left the list (archive, delete, hide): their
    /// message marks and their waiting messages go with them; whoever
    /// watched them is told they were closed, and their own watches go
    /// (6.3).
    pub(crate) fn forget_session_messages(&mut self, sessions: &[String], delete: bool, cx: &mut Context<Self>) {
        for session in sessions {
            self.notify_watchers(session, "was closed", cx);
        }
        if delete {
            for id in sessions {
                self.registry.orchestra.workers.remove(id);
                self.registry.orchestra.agent_opened.remove(id);
                self.registry.orchestra.ending.remove(id);
            }
        }
        self.registry.orchestra.watches.forget_watchers(sessions);
        self.registry.orchestra.inbox.forget(sessions);
        self.registry.orchestra.opens.forget(|opener| sessions.contains(opener));
        self.registry.orchestra.wakes.forget(|(from, to)| sessions.contains(from) || sessions.contains(to));
        self.session_list.update(cx, |list, cx| {
            for session in sessions {
                list.set_message_mark(session, None, cx);
            }
        });
    }

    /// `task_send`: a message to one of the caller's tasks' worker, from
    /// its lead. With `amend` the lead revises the task first (docs/90 5.3,
    /// D19): the row's criteria (and scope) change, so the worker and
    /// Baaz's check agree, and the worker is told the revised list.
    fn task_send_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        // docs/90 6.7: the text inline, or a long one from brief_file.
        let words = match words_or_brief_file(&call.params, "text", &call.root) {
            Ok(words) => words,
            Err(refusal) => return call.answer(Err(refuse(refusal))),
        };
        let (Some(id), Some(words)) = (text(&call.params, "task"), words) else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the task and the text (or brief_file)"))));
        };
        let amendment = match call.params.get("amend") {
            None | Some(Value::Null) => None,
            Some(amend) => {
                let amendment = core::Amendment {
                    criteria: amend.get("criteria").map(|_| texts(amend, "criteria")),
                    scope: amend.get("scope").map(|_| texts(amend, "scope")),
                };
                if amendment.is_empty() {
                    return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "amend takes criteria, scope or both"))));
                }
                Some(amendment)
            }
        };
        let lead = call.session.clone();
        let root = call.root.clone();
        let amended = amendment.is_some();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    with_db(move |conn| -> Result<(Task, String), Refusal> {
                        let mut task = crate::db::tasks::load(conn, &id).ok().flatten().ok_or_else(|| Refusal::new(Code::NotFound, "no such task"))?;
                        if task.lead_session != lead {
                            return Err(Refusal::new(Code::NotYours, format!("task {} is another session's", task.id)));
                        }
                        if task.worker_session.is_none() {
                            return Err(Refusal::new(Code::WrongState, format!("task {} has no worker yet ({})", task.id, task.status.as_str())));
                        }
                        let mut words = words;
                        if let Some(amendment) = &amendment {
                            task.amend(amendment, proof_for, now())?;
                            crate::db::tasks::save(conn, &task).map_err(|e| Refusal::new(Code::WrongState, e.to_string()))?;
                            words.push_str(&amendment.told(&task));
                        }
                        Ok((task, words))
                    })
                    .unwrap_or_else(|| Err(Refusal::new(Code::WrongState, "Baaz's database is not open")))
                })
                .await;
            let outcome = match found {
                Err(refusal) => Err(refuse(refusal)),
                Ok((task, words)) => {
                    let worker = task.worker_session.clone().unwrap_or_default();
                    let delivered = this
                        .update(cx, |this, cx| {
                            // docs/90 12.3: a watched session that was given
                            // more than its lead has is the person's again.
                            let root = std::path::Path::new(&root);
                            if let Some(WakeAsk { why, .. }) = task.watched.then(|| this.why_ask_to_wake(&task.lead_session, root, &worker, cx)).flatten() {
                                return Err(refuse(Refusal::new(Code::MorePermitted, format!("{why} Use session_send, which asks the person"))));
                            }
                            this.deliver_from(&task.lead_session, &worker, &words, cx)
                        })
                        .unwrap_or_else(|_| Err("the window closed".into()));
                    delivered.map(|mut v| {
                        if amended {
                            v["criteria"] = json!(task.criteria.iter().map(|c| c.text.clone()).collect::<Vec<_>>());
                            v["scope"] = json!(task.scope);
                        }
                        v
                    })
                }
            };
            call.answer(outcome);
        })
        .detach();
    }

    /// `session_watch`: existing sessions become the caller's tasks, so
    /// the verdict (14.5) and the land (14.8) apply to them.
    fn session_watch_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let sessions = texts(&call.params, "sessions");
        if sessions.is_empty() {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the sessions to watch"))));
        }
        if call.params.get("notify").and_then(Value::as_bool).unwrap_or(false) {
            let answer = self.watch_for_notice(&call.session, &sessions, cx);
            return call.answer(answer);
        }
        let mut tasks = Vec::new();
        for session in &sessions {
            if session == &call.session {
                return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "a session cannot watch itself"))));
            }
            let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), session, cx) else {
                return call.answer(Err(refuse(Refusal::new(Code::NotFound, format!("session {session} is not open in Baaz")))));
            };
            // docs/90 12.3: a lead steers its tasks as their lead, so a
            // session it may not wake by itself does not become one.
            if let Some(WakeAsk { why, .. }) = self.why_ask_to_wake(&call.session, &call.root, session, cx) {
                return call.answer(Err(refuse(Refusal::new(Code::MorePermitted, format!("{why} It cannot become your task: watch it with notify, or send it a message with session_send, which asks the person")))));
            }
            let rt = runtime.read(cx);
            let workspace = rt.workspace_path().to_owned();
            let title = self.session_list.read(cx).sessions.iter().find(|row| &row.id == session).map(|row| row.label.clone()).unwrap_or_else(|| session.clone());
            let working = rt.working();
            tasks.push(Task {
                id: format!("task-{}", uuid::Uuid::new_v4().simple()),
                lead_session: call.session.clone(),
                lead_provider: String::new(),
                worker_session: Some(session.clone()),
                provider: rt.provider_kind().as_str().to_owned(),
                model: None,
                parent: None,
                depth: 1,
                role: Role::Writer,
                worktree: Self::in_worktree(&workspace).then_some(workspace),
                status: if working { Status::Running } else { Status::Reported },
                title,
                prompt: String::new(),
                inputs: Vec::new(),
                criteria: Vec::new(),
                check: text(&call.params, "check"),
                scope: Vec::new(),
                verdict: None,
                report: None,
                budget: Budget::default(),
                used_tokens: 0,
                generation: 0,
                after: Vec::new(),
                watched: true,
                past_workers: Vec::new(),
                base: None,
                fixups: 0,
                stall: None,
                prodded: None,
                effort: None,
                created_at: now(),
                updated_at: now(),
                started_at: Some(now()),
            });
        }
        // docs/90 12.9: Baaz runs the check itself.
        let agreed = self.agree_check(&call.session, &call.root, text(&call.params, "check"), cx);
        cx.spawn(async move |this, cx| match agreed.await {
            Ok(()) => drop(this.update(cx, |this, cx| this.watch_as_tasks(call, tasks, cx))),
            Err(why) => call.answer(Err(refuse(Refusal::new(Code::WrongState, why)))),
        })
        .detach();
    }

    /// The watched sessions become `call`'s tasks.
    fn watch_as_tasks(&mut self, call: PaneCall, tasks: Vec<Task>, cx: &mut Context<Self>) {
        for task in &tasks {
            if let Some(worker) = &task.worker_session {
                self.registry.orchestra.workers.insert(worker.clone(), task.id.clone());
                let lead = task.lead_session.clone();
                self.session_list.update(cx, |list, cx| list.set_worker_lead(worker, &lead, cx));
            }
        }
        let rows: Vec<Value> = tasks.iter().map(|t| task_summary(t, None)).collect();
        call.answer(Ok(json!({"watching": rows})));
        let lead = call.session.clone();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    let state = crate::store::support_dir();
                    let mut saved = Vec::new();
                    for mut task in tasks {
                        // A watched worktree counts its commits from where it
                        // was cut.
                        if let Some(folder) = &task.worktree {
                            task.base = baaz_core::worktrees::by_path(&state, std::path::Path::new(folder)).map(|w| w.base);
                        }
                        let effect = (task.status == Status::Reported).then_some(Effect::Check);
                        let row = task.clone();
                        with_db(move |conn| crate::db::tasks::save_with(conn, &row, effect.as_ref()).ok());
                        saved.push(task);
                    }
                    saved
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.refresh_workers(&lead, cx);
                // A watched session already idle is checked at once (14.5).
                for task in saved.into_iter().filter(|t| t.status == Status::Reported) {
                    this.check_task(task, cx);
                }
            });
        })
        .detach();
    }

    /// `task_wait`: up to 60 seconds for a task to settle (short only: a
    /// lead is woken when its tasks settle, 14.6).
    fn task_wait_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let Some(id) = text(&call.params, "task") else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the task"))));
        };
        let seconds = call.params.get("seconds").and_then(Value::as_u64).unwrap_or(30).clamp(1, 60);
        let lead = call.session.clone();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
                    loop {
                        let (id2, lead2) = (id.clone(), lead.clone());
                        let found = with_db(move |conn| crate::db::tasks::load(conn, &id2).ok().flatten()).flatten();
                        match found {
                            None => break (call.answer(Err(refuse(Refusal::new(Code::NotFound, format!("no task {id}"))))), None),
                            Some(task) if task.lead_session != lead2 => {
                                break (call.answer(Err(refuse(Refusal::new(Code::NotYours, format!("task {id} is another session's"))))), None)
                            }
                            Some(task) if task.status.settled() || std::time::Instant::now() >= deadline => {
                                let mut v = task_summary(&task, None);
                                if !task.status.settled() {
                                    v["note"] = json!("not settled yet; end your turn and you will be woken when it is");
                                }
                                break (call.answer(Ok(v)), Some(task));
                            }
                            Some(_) => std::thread::sleep(std::time::Duration::from_millis(500)),
                        }
                    }
                })
                .await;
            // docs/90 1.8: the lead has read the ended task; its worker lets go.
            if let (_, Some(task)) = read {
                let _ = this.update(cx, |this, cx| this.release_ended_workers(std::slice::from_ref(&task), cx));
            }
        })
        .detach();
    }
}

/// How long a check may run before it fails (docs/85 14.5).
const CHECK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(600);
/// How long after `task_stop` an unused worktree is let go (docs/90 5.6):
/// the worker's interrupt lands first, so nothing writes into a folder
/// being removed.
const STOP_SETTLE: std::time::Duration = std::time::Duration::from_secs(5);

impl Harness {
    /// The caller's task, as a worker: from the bridge's session (rule 20).
    /// A worker of an earlier attempt is a stale generation.
    fn worker_task(caller: String) -> Result<Task, Refusal> {
        with_db(move |conn| -> Result<Task, Refusal> {
            if let Some(task) = crate::db::tasks::for_worker(conn, &caller).ok().flatten() {
                return Ok(task);
            }
            let all = crate::db::tasks::load_all(conn).unwrap_or_default();
            if let Some(task) = all.iter().find(|t| t.past_workers.contains(&caller)) {
                return Err(Refusal::new(Code::StaleGeneration, format!("task {} was retried; this session ran an earlier attempt", task.id)));
            }
            Err(Refusal::new(Code::NotFound, "this session was not given a task"))
        })
        .unwrap_or_else(|| Err(Refusal::new(Code::WrongState, "Baaz's database is not open")))
    }

    /// `report`: the worker says it is done; Baaz checks (14.5).
    fn report_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let caller = call.session.clone();
        let params = call.params.clone();
        cx.spawn(async move |this, cx| {
            let reported = cx
                .background_spawn(async move {
                    let mut task = Self::worker_task(caller)?;
                    task.accepts_report(task.generation)?;
                    let claims: Vec<core::Claim> = params.get("criteria").and_then(|c| serde_json::from_value(c.clone()).ok()).unwrap_or_default();
                    core::match_claims(&task.criteria, &claims)?;
                    task.report = Some(json!({"result": params.get("result").cloned().unwrap_or(Value::Null), "criteria": claims}));
                    task.move_to(Status::Reported, now())?;
                    let saved = task.clone();
                    with_db(move |conn| crate::db::tasks::save_with(conn, &saved, Some(&Effect::Check)).ok());
                    Ok::<Task, Refusal>(task)
                })
                .await;
            match reported {
                Ok(task) => {
                    call.answer(Ok(json!({"reported": task.id, "note": "Baaz checks the work now; you may be asked to fix something"})));
                    let _ = this.update(cx, |this, cx| this.check_task(task, cx));
                }
                Err(refusal) => call.answer(Err(refuse(refusal))),
            }
        })
        .detach();
    }

    /// `escalate`: the task pauses for the person; the question shows as a
    /// card in the lead's transcript and the worker's.
    fn escalate_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let Some(question) = text(&call.params, "question") else {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "ask a question"))));
        };
        let options = texts(&call.params, "options");
        let caller = call.session.clone();
        cx.spawn(async move |this, cx| {
            let paused = cx
                .background_spawn(async move {
                    let mut task = Self::worker_task(caller)?;
                    task.move_to(Status::NeedsYou, now())?;
                    let saved = task.clone();
                    with_db(move |conn| crate::db::tasks::save(conn, &saved).ok());
                    Ok::<Task, Refusal>(task)
                })
                .await;
            match paused {
                Ok(task) => {
                    call.answer(Ok(json!({"escalated": task.id, "note": "the person is asked; stop here and wait for their answer"})));
                    let _ = this.update(cx, |this, cx| {
                        this.refresh_workers(&task.lead_session, cx);
                        let card = format!("escalation-{}-{}", task.id, task.updated_at);
                        let header = format!("{} asks", task.title);
                        for session in [Some(task.lead_session.clone()), task.worker_session.clone()].into_iter().flatten() {
                            if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &session, cx) {
                                let (card, id, header, question, options) = (card.clone(), task.id.clone(), header.clone(), question.clone(), options.clone());
                                runtime.update(cx, |rt, cx| rt.post_escalation(&card, &id, &header, &question, options, cx));
                            }
                        }
                    });
                }
                Err(refusal) => call.answer(Err(refuse(refusal))),
            }
        })
        .detach();
    }

    /// The person answered an escalation: both cards settle, the worker
    /// hears the answer, the task runs again.
    pub(crate) fn escalation_answered(&mut self, task_id: &str, card_id: &str, answer: &str, cx: &mut Context<Self>) {
        let id = task_id.to_owned();
        let (card, words) = (card_id.to_owned(), answer.to_owned());
        cx.spawn(async move |this, cx| {
            let task = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut task = crate::db::tasks::load(conn, &id).ok().flatten()?;
                        task.move_to(Status::Running, now()).ok()?;
                        task.prodded = None;
                        crate::db::tasks::save(conn, &task).ok()?;
                        Some(task)
                    })
                    .flatten()
                })
                .await;
            let Some(task) = task else { return };
            let _ = this.update(cx, |this, cx| {
                this.refresh_workers(&task.lead_session, cx);
                for session in [Some(task.lead_session.clone()), task.worker_session.clone()].into_iter().flatten() {
                    if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &session, cx) {
                        runtime.update(cx, |rt, _| rt.settle_escalation_card(&card, aui_protocol::Answer { selected: Vec::new(), other: Some(words.clone()) }));
                    }
                    // docs/90 6.9: both rows stand down off the answered card.
                    this.sync_row_live(&session, false, cx);
                }
                if let Some(runtime) = task.worker_session.as_deref().and_then(|w| this.registry.find_runtime(this.active.as_ref(), w, cx)) {
                    runtime.update(cx, |rt, cx| rt.send_or_queue(baaz_core::origin::from_baaz(&format!("The person answered your question: {words}")), cx));
                }
            });
        })
        .detach();
    }

    /// The verdict (docs/85 14.5): for a writer, a commit exists, the diff
    /// stays in scope, and the check passes; for a reviewer or helper, its
    /// report is the verdict. A failing check gets one automatic fix-up
    /// turn with the failing tail, then needs the person. A check that
    /// could not run (a missing tool) is Baaz's and is never sent to the
    /// worker ([`run_task_check`], docs/90 5.10). Off the UI thread; the
    /// check runs in the task's worktree with the lead's dependencies cloned in,
    /// one at a time per project (rule 29: under the worker's own mode,
    /// which already ran its commands there).
    pub(crate) fn check_task(&mut self, task: Task, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let lead_root = this.update(cx, |this, cx| this.session_workspace(&task.lead_session, cx)).ok().map(std::path::PathBuf::from);
            // docs/90 12.9: a check the task does not name is the project's,
            // and the person agrees to one its file declares.
            let counted = task.clone();
            let runs = cx.background_spawn(async move { counted.role.writes() && commits_of(&counted) > 0 }).await;
            let check = match task.check.clone() {
                Some(command) => Ok(baaz_core::checks::Check::Command(command)),
                None if runs => {
                    let dir = std::path::PathBuf::from(task.worktree.clone().unwrap_or_default());
                    match this.update(cx, |this, cx| this.project_check(task.lead_session.clone(), dir, cx)) {
                        Ok(asked) => asked.await,
                        Err(_) => return,
                    }
                }
                None => Ok(baaz_core::checks::Check::Parse),
            };
            let (task, fixup) = cx.background_spawn(async move { judge(task, lead_root.as_deref(), check) }).await;
            let saved = task.clone();
            cx.background_spawn(async move {
                with_db(move |conn| {
                    let _ = crate::db::tasks::save(conn, &saved);
                    if let Ok(pending) = crate::db::tasks::pending(conn) {
                        for item in pending.iter().filter(|i| i.task_id == saved.id && i.effect == Effect::Check) {
                            let _ = crate::db::tasks::mark_done(conn, item.id);
                        }
                    }
                });
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.refresh_workers(&task.lead_session, cx);
                if let Some(text) = fixup {
                    if let Some(runtime) = task.worker_session.as_deref().and_then(|w| this.registry.find_runtime(this.active.as_ref(), w, cx)) {
                        runtime.update(cx, |rt, cx| rt.send_or_queue(text, cx));
                    }
                } else {
                    this.task_settled(task, cx);
                }
            });
        })
        .detach();
    }

    /// A task settled (docs/85 14.6): tasks waiting on it start without the
    /// lead, carrying its report and branch; the lead is woken once — when
    /// all its tasks have settled, or now when this one needs the person or
    /// failed.
    pub(crate) fn task_settled(&mut self, task: Task, cx: &mut Context<Self>) {
        let lead = task.lead_session.clone();
        let urgent = matches!(task.status, Status::NeedsYou | Status::Failed) || stopped_without_reporting(&task);
        if matches!(task.status, Status::Stopped | Status::Failed) {
            let ended = task.clone();
            cx.background_spawn(async move { release_task_worktree(&crate::store::support_dir(), &ended) }).detach();
        }
        cx.spawn(async move |this, cx| {
            let (released, wake) = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut all = crate::db::tasks::load_all(conn).unwrap_or_default();
                        // A passed review settles the reviewed tasks' reviewer-proven lines.
                        for id in core::apply_review(&task, &mut all) {
                            if let Some(t) = all.iter().find(|t| t.id == id) {
                                let _ = crate::db::tasks::save(conn, t);
                            }
                        }
                        let mut released = Vec::new();
                        for waiting in all.iter().filter(|t| t.status == Status::Waiting && t.after.contains(&task.id) && t.ready(&all)) {
                            let mut t = waiting.clone();
                            for id in t.after.clone() {
                                if let Some(prev) = all.iter().find(|p| p.id == id) {
                                    if let Some(result) = prev.report.as_ref().and_then(|r| r.get("result")).and_then(Value::as_str) {
                                        t.inputs.push(format!("Result of \"{}\": {result}", prev.title));
                                    }
                                    if let Some(tree) = &prev.worktree {
                                        let branch = baaz_core::git_ops::read_tree(std::path::Path::new(tree)).map(|g| g.branch).unwrap_or_default();
                                        t.inputs.push(format!("\"{}\" is on branch {branch} in {tree}", prev.title));
                                    }
                                }
                            }
                            if t.move_to(Status::Queued, now()).is_ok() && crate::db::tasks::save_with(conn, &t, Some(&Effect::Start { generation: t.generation })).is_ok() {
                                released.push(t);
                            }
                        }
                        let mine = crate::db::tasks::for_lead(conn, &lead).unwrap_or_default();
                        let all_settled = !mine.is_empty() && mine.iter().all(|t| t.status.settled());
                        let wake = (urgent || all_settled).then(|| (lead.clone(), mine));
                        (released, wake)
                    })
                    .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some((lead, _)) = wake.as_ref() {
                    this.refresh_workers(lead, cx);
                }
                for t in released {
                    let root = this.session_workspace(&t.lead_session, cx);
                    let mode = this
                        .registry
                        .find_runtime(this.active.as_ref(), &t.lead_session, cx)
                        .and_then(|rt| worker_mode(&t, rt.read(cx).mode()))
                        .unwrap_or(aui_protocol::PermissionMode::DenyUnmatched);
                    this.start_worker(t, mode, root, cx);
                }
                if let Some((lead, tasks)) = wake {
                    this.wake_lead(&lead, &tasks, cx);
                }
            });
        })
        .detach();
    }

    /// One message to the lead: each task's state, per criterion.
    fn wake_lead(&mut self, lead: &str, tasks: &[Task], cx: &mut Context<Self>) {
        let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), lead, cx) else { return };
        runtime.update(cx, |rt, cx| rt.send_or_queue(wake_text(tasks), cx));
        // docs/90 1.8: the wake carries every ended task's result.
        self.release_ended_workers(tasks, cx);
    }

    /// docs/90 1.8 (F-092): a worker whose task ended — passed, failed,
    /// stopped or landed — lets go of its CLI once its lead has the result:
    /// its runtime leaves the registry and its lane hangs up. A worker on
    /// screen (in the centre, or open beside its lead) stays until it is
    /// left; one that needs the person stays. Reopening the worker later
    /// resumes it like any stored session; a fix asked for in it reopens its
    /// task as before.
    pub(crate) fn release_ended_workers(&mut self, tasks: &[Task], cx: &mut Context<Self>) {
        for task in tasks {
            // docs/90 F-354: a worker reports while its turn still runs; let
            // go then, its chat kept a "Stopped" nobody asked for and lost
            // its closing words. It goes once the turn has ended.
            let Some(worker) = task.worker_session.as_deref() else { continue };
            let reported = matches!(task.status, Status::Passed | Status::Failed | Status::Landed);
            if reported && self.worker_in_turn(worker, cx) && self.registry.orchestra.ending.insert(worker.to_owned()) {
                self.release_after_turn(task.id.clone(), worker.to_owned(), cx);
            }
            if !self.registry.orchestra.ending.contains(worker) {
                self.release_ended_worker(task, cx);
            }
        }
    }

    pub(crate) fn worker_in_turn(&self, worker: &str, cx: &Context<Self>) -> bool {
        self.registry.find_runtime(self.active.as_ref(), worker, cx).is_some_and(|rt| rt.read(cx).is_sending())
    }

    fn release_ended_worker(&mut self, task: &Task, cx: &mut Context<Self>) {
        if !matches!(task.status, Status::Passed | Status::Failed | Status::Stopped | Status::Landed) {
            return;
        }
        let Some(worker) = task.worker_session.as_deref() else { return };
        let on_screen = self.active.as_ref().is_some_and(|view| view.read(cx).rt(cx).session_id == worker)
            || self.right_pane.read(cx).worker.as_ref().is_some_and(|(view, _)| view.read(cx).rt(cx).session_id == worker);
        if on_screen {
            return;
        }
        // docs/90 5.9: the jobs the worker started in the terminal are
        // its lead's to stop from now on.
        let lead = task.lead_session.clone();
        self.terminal_host(cx).update(cx, |host, _| host.rehome_tabs(worker, &lead));
        let Some((runtime, _view)) = self.registry.take(worker) else { return };
        crate::baaz_log!("orchestra: {} ended ({}); releasing worker {worker}", task.id, task.status.as_str());
        runtime.update(cx, |rt, _| rt.shutdown_lane());
        // docs/90 5.5 (F-107): a released worker sends no more
        // events, so its row stops spinning here.
        let before = self.session_list.read(cx).sessions.iter().find(|row| row.id == worker && row.running).cloned();
        if let Some(before) = before {
            self.session_list.update(cx, |list, _| {
                if let Some(row) = list.sessions.iter_mut().find(|row| row.id == worker) {
                    row.running = false;
                }
            });
            // The list's owner redraws the one row.
            self.invalidate_row(&before, cx);
        }
        self.registry.orchestra.workers.remove(worker);
        self.terminal_service.set_worker_lead(worker, None);
        self.registry.resubscribe(self.active.as_ref(), cx);
    }

    /// Let `worker` go when its running turn has ended, or after a minute.
    /// Asked to fix something meanwhile, its task is no longer ended and it
    /// stays.
    fn release_after_turn(&mut self, task: String, worker: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            for _ in 0..60 {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                let running = this.update(cx, |this, cx| this.worker_in_turn(&worker, cx));
                if !running.unwrap_or(false) {
                    break;
                }
            }
            let task = cx.background_spawn(async move { with_db(move |conn| crate::db::tasks::load(conn, &task).ok().flatten()).flatten() }).await;
            let _ = this.update(cx, |this, cx| {
                this.registry.orchestra.ending.remove(&worker);
                if let Some(task) = task {
                    this.release_ended_worker(&task, cx);
                }
            });
        })
        .detach();
    }
}

/// docs/90 5.6 (F-086, D20): a task that ended Stopped or failed lets go of
/// its worktree at once when nothing was committed on it
/// ([`baaz_core::worktrees::release_ended_task`]); one with commits is kept
/// until its lead is archived ([`archive_lead_task_worktrees`]). Blocking.
pub(crate) fn release_task_worktree(state_dir: &std::path::Path, task: &Task) {
    if !matches!(task.status, Status::Stopped | Status::Failed) {
        return;
    }
    let Some(folder) = task.worktree.as_deref() else { return };
    let Some(worktree) = baaz_core::worktrees::by_path(state_dir, std::path::Path::new(folder)) else { return };
    match baaz_core::worktrees::one_at_a_time(|| baaz_core::worktrees::release_ended_task(state_dir, &worktree, &task.id)) {
        Ok(released) => crate::baaz_log!("orchestra: {} ended ({}); its worktree {released:?}", task.id, task.status.as_str()),
        Err(why) => crate::baaz_log!("orchestra: {} ended; its worktree stays ({why})", task.id),
    }
}

/// docs/90 5.10 (F-086): at launch, every live task worktree (`task-…`)
/// left behind is let go by 5.6's rules: its task gone → removed when
/// nothing was committed on it, else archived (work saved, folder gone and
/// unlocked, branch kept); its task Stopped or failed → released
/// ([`release_task_worktree`]: kept only while it holds commits); a settled
/// task whose lead is archived (`archived_leads`) → archived. A running or
/// passed task's worktree stays. Returns how many went. Blocking.
pub(crate) fn sweep_task_worktrees(state_dir: &std::path::Path, tasks: &[Task], archived_leads: &std::collections::HashSet<String>) -> usize {
    let mut gone = 0;
    for worktree in baaz_core::worktrees::live_rows(state_dir).into_iter().filter(|w| w.name.starts_with("task-")) {
        let folder = worktree.path.to_string_lossy();
        let owner = tasks.iter().find(|t| t.worktree.as_deref() == Some(folder.as_ref()));
        let went = match owner {
            None => baaz_core::worktrees::one_at_a_time(|| {
                let key = worktree.name.clone();
                match baaz_core::worktrees::release_ended_task(state_dir, &worktree, &key)? {
                    baaz_core::worktrees::Released::Removed => Ok(true),
                    baaz_core::worktrees::Released::Kept => baaz_core::worktrees::archive(state_dir, &worktree, &key).map(|_| true),
                }
            }),
            Some(task) if task.status.settled() && archived_leads.contains(&task.lead_session) => {
                archive_lead_task_worktrees(state_dir, std::slice::from_ref(task));
                Ok(!worktree.path.exists())
            }
            Some(task) if matches!(task.status, Status::Stopped | Status::Failed) => {
                release_task_worktree(state_dir, task);
                Ok(!worktree.path.exists())
            }
            Some(_) => Ok(false),
        };
        match went {
            Ok(true) => {
                crate::baaz_log!("orchestra: swept the stale task worktree {}", worktree.path.display());
                gone += 1;
            }
            Ok(false) => {}
            Err(why) => crate::baaz_log!("orchestra: the task worktree {} stays ({why})", worktree.path.display()),
        }
    }
    gone
}

/// docs/90 5.6: the lead sessions `leads` were archived: every settled task
/// of theirs that still has a worktree has it archived (work saved to a
/// ref, folder removed and unlocked, branch kept). Blocking.
pub(crate) fn archive_lead_task_worktrees(state_dir: &std::path::Path, tasks: &[Task]) {
    for task in tasks.iter().filter(|t| t.status.settled()) {
        let Some(folder) = task.worktree.as_deref() else { continue };
        let Some(worktree) = baaz_core::worktrees::by_path(state_dir, std::path::Path::new(folder)) else { continue };
        if let Err(why) = baaz_core::worktrees::one_at_a_time(|| baaz_core::worktrees::archive(state_dir, &worktree, &task.id)) {
            crate::baaz_log!("orchestra: {}'s worktree stays after its lead was archived ({why})", task.id);
        }
    }
}

/// Cut a writer's worktree from its lead's current state (docs/90 5.1,
/// D18): the lead folder's `HEAD` plus a snapshot of its uncommitted work
/// ([`baaz_core::worktrees::lead_state`]), never `origin`. Sets the task's
/// `worktree` and `base` (the snapshot: what the done-check and `task_land`
/// measure from), gives it a copy-on-write clone of the lead's installed
/// dependencies (docs/90 5.10, 5.11, [`baaz_core::worktrees::lend_dependencies`])
/// and returns the worktree with the tool result's account of what was
/// carried, what was left out and what was cloned (or linked). Blocking.
pub(crate) fn cut_writer_worktree(task: &mut Task, state_dir: &std::path::Path, root: &std::path::Path, project: Option<&str>, prefix: &str) -> Result<(baaz_core::worktrees::Worktree, Value), String> {
    let lead = baaz_core::worktrees::lead_state(root)?;
    let short: String = task.id.trim_start_matches("task-").chars().take(8).collect();
    let worktree = baaz_core::worktrees::create(&baaz_core::worktrees::CreateSpec {
        state_dir,
        project_root: root,
        project_id: project,
        branch_prefix: prefix,
        name: Some(&format!("task-{short}")),
        base: Some(&lead.commit),
    })?;
    task.worktree = Some(worktree.path.to_string_lossy().into_owned());
    task.base = Some(worktree.base.clone());
    // docs/90 5.10 (F-124), 5.11 (F-128): the worker (and Baaz's check)
    // find the lead's installed dependencies there, never a missing tool,
    // as a clone of its own that it may write into.
    let lent = baaz_core::worktrees::lend_dependencies(root, &worktree.path);
    let skipped: Vec<Value> = lead.skipped.iter().map(|(path, why)| json!({"path": path, "why": why})).collect();
    let mut carried = json!({
        "branch": worktree.branch,
        "from": lead.head,
        "carried": lead.carried,
        "skipped": skipped,
        "note": if lead.carried.is_empty() { "cut from this folder's HEAD; there was no uncommitted work to carry" } else { "cut from this folder's HEAD plus its uncommitted work (carried); the worker is judged and landed only on what it changes after that" },
    });
    if lead.skipped_more > 0 {
        carried["skipped_more"] = json!(lead.skipped_more);
    }
    if !lent.cloned.is_empty() {
        carried["dependencies"] = json!({"cloned_from_this_folder": lent.cloned, "note": "the installed dependencies are a copy of this folder's, the worker's own to write into; do not install them again"});
    }
    if !lent.linked.is_empty() {
        carried["dependencies"]["linked_from_this_folder"] = json!(lent.linked);
        carried["dependencies"]["linked_note"] = json!("these could not be copied here, so they are links to this folder's: a write there changes this folder's");
    }
    Ok((worktree, carried))
}

/// What a writer itself changed, for its scope (docs/90 5.2, F-080): the
/// paths changed since its base (the lead's snapshot, 5.1) — or, when the
/// lead's branch has moved on and the worker took it in, since the
/// merge-base with it — less every path whose content in the worker's
/// `HEAD` equals the lead folder's (its `HEAD` or its file on disk): a
/// baseline the worker carried, or one the lead committed after the cut,
/// never counts. `lead` is the lead's folder; `None` skips both. Blocking.
pub(crate) fn own_changes(task: &Task, base: &str, lead: Option<&std::path::Path>) -> Vec<String> {
    let git = |args: &[&str]| task_git(task, args);
    let lead_head = lead.and_then(|lead| lead_git(lead, &["rev-parse", "--verify", "HEAD^{commit}"]));
    let mut from = base.to_owned();
    if let Some(lead_head) = &lead_head {
        if let Some(meet) = git(&["merge-base", "HEAD", lead_head]) {
            // The lead moved on and the worker's branch holds that: measure
            // from where the two meet, never from behind it.
            if meet != from && git(&["merge-base", "--is-ancestor", &from, &meet]).is_some() {
                from = meet;
            }
        }
    }
    let changed: Vec<String> = git(&["diff", "--name-only", "--no-renames", &format!("{from}..HEAD")]).map(|s| s.lines().map(str::to_owned).collect()).unwrap_or_default();
    let Some(lead) = lead else { return changed };
    changed
        .into_iter()
        .filter(|path| {
            let mine = git(&["rev-parse", "--verify", "--quiet", &format!("HEAD:{path}")]);
            let in_lead_head = lead_head.as_ref().and_then(|head| lead_git(lead, &["rev-parse", "--verify", "--quiet", &format!("{head}:{path}")]));
            let on_disk = lead.join(path);
            let in_lead_files = if on_disk.is_file() { lead_git(lead, &["hash-object", "--", path]) } else { None };
            let same = match &mine {
                Some(blob) => in_lead_head.as_ref() == Some(blob) || in_lead_files.as_ref() == Some(blob),
                // Deleted by the worker: the lead has it nowhere either.
                None => in_lead_head.is_none() && !on_disk.exists(),
            };
            !same
        })
        .collect()
}

/// `git <args>` in the lead's folder: trimmed output, `None` on failure.
fn lead_git(lead: &std::path::Path, args: &[&str]) -> Option<String> {
    provider::env_path::background_git(lead, args).ok()?.output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
}

/// The verdict on `task` (blocking): the task with its new status and
/// verdict, and — for the one automatic fix-up — the message to its worker.
/// Its scope is judged on what the worker itself changed ([`own_changes`];
/// `lead` is the lead's folder). `check` is what it runs, or why it may not
/// ([`Harness::project_check`]).
pub(crate) fn judge(mut task: Task, lead: Option<&std::path::Path>, check: Result<baaz_core::checks::Check, String>) -> (Task, Option<String>) {
    let at = now();
    let _ = task.move_to(Status::Checking, at);
    if !task.role.writes() {
        let reviewer_ok = task.report.is_some();
        let lines: Vec<Value> = task.criteria.iter().map(|c| core::criterion_line(c, None, None, Some(reviewer_ok))).collect();
        task.verdict = Some(json!({"passed": reviewer_ok, "by": "the report", "criteria": lines}));
        let _ = task.move_to(if reviewer_ok { Status::Passed } else { Status::Failed }, at);
        return (task, None);
    }
    let folder = task.worktree.clone().unwrap_or_default();
    let dir = std::path::Path::new(&folder);
    let git = |args: &[&str]| task_git(&task, args);
    let base = task.base.clone().unwrap_or_else(|| "HEAD~1".into());
    let commits = commits_of(&task);
    let dirty = git(&["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
    let changed: Vec<String> = git(&["diff", "--name-only", &format!("{base}..HEAD")]).map(|s| s.lines().map(str::to_owned).collect()).unwrap_or_default();
    let (check, not_agreed) = match check {
        Ok(check) => (check, None),
        Err(why) => (baaz_core::checks::detect(dir), Some(why)),
    };
    let own = own_changes(&task, &base, lead);
    let out_of_scope: Vec<String> = if task.scope.is_empty() { Vec::new() } else { own.iter().filter(|f| !task.scope.iter().any(|s| f.starts_with(s.as_str()))).cloned().collect() };
    let check_files: Vec<String> = own.iter().filter(|f| touches_check(&check, f)).cloned().collect();
    let mut failures: Vec<String> = Vec::new();
    if commits == 0 {
        failures.push(if dirty { "the work is not committed".into() } else { "there is no commit".into() });
    }
    if !out_of_scope.is_empty() {
        failures.push(format!("files outside the task's scope changed: {}", out_of_scope.join(", ")));
    }
    let (passed, tail, environment) = if commits == 0 {
        (false, String::new(), None)
    } else if let Some(why) = not_agreed {
        (false, String::new(), Some(why))
    } else {
        match &check {
            baaz_core::checks::Check::Command(command) => run_task_check(dir, command, lead),
            baaz_core::checks::Check::Parse => match baaz_core::checks::parse_files(dir, &changed) {
                Ok(()) => (true, String::new(), None),
                Err(why) => (false, why, None),
            },
        }
    };
    // A check that could not run (a missing tool or dependency folder) is
    // Baaz's, never the worker's to fix (docs/90 5.10, F-124).
    if commits > 0 && !passed && environment.is_none() {
        failures.push(format!("{} failed", check.describe()));
    }
    let short_tail: String = tail.lines().rev().take(30).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    let claims: Vec<core::Claim> = task.report.as_ref().and_then(|r| r.get("criteria")).and_then(|c| serde_json::from_value(c.clone()).ok()).unwrap_or_default();
    let matched = core::match_claims(&task.criteria, &claims).unwrap_or_else(|_| vec![None; task.criteria.len()]);
    let ok = failures.is_empty() && environment.is_none();
    // A check that could not run proves nothing either way (F-199).
    let lines: Vec<Value> = task.criteria.iter().zip(&matched).map(|(c, claim)| core::criterion_line(c, claim.as_ref(), environment.is_none().then_some(ok), None)).collect();
    task.verdict = Some(json!({
        "passed": ok,
        "check": check.describe(),
        "commits": commits,
        "failures": failures,
        "check_files_touched": check_files,
        "tail": if ok { Value::Null } else { json!(short_tail) },
        "criteria": lines,
    }));
    if let (Some(verdict), Some(cause)) = (task.verdict.as_mut(), &environment) {
        verdict["cause"] = json!(cause);
        verdict["environment"] = json!(format!("Baaz could not run {} where the worker's change is: {cause}. This is Baaz's, not the worker's work.", check.describe()));
    }
    if ok {
        let _ = task.move_to(Status::Passed, at);
        return (task, None);
    }
    // Only the worker's own failures go back to it; one that is only
    // Baaz's needs the person (or the lead) instead.
    if task.fixups == 0 && !failures.is_empty() {
        task.fixups = 1;
        task.prodded = None;
        let _ = task.move_to(Status::Running, at);
        let tail_block = if short_tail.is_empty() { String::new() } else { format!("\nThe end of the check's output:\n```\n{short_tail}\n```") };
        let message = baaz_core::origin::from_baaz(&format!("Baaz checked your work and it is not done yet:\n- {}{tail_block}\nFix it, commit, and call report again.", failures.join("\n- ")));
        return (task, Some(message));
    }
    let _ = task.move_to(Status::NeedsYou, at);
    (task, None)
}

/// Run a writer's check `command` in its worktree `dir` (docs/90 5.10,
/// F-124): one at a time per project ([`baaz_core::checks::one_at_a_time`]),
/// with the lead folder's installed dependencies cloned in first
/// ([`baaz_core::worktrees::lend_dependencies`]; 5.11). A failure that is the
/// environment's ([`baaz_core::checks::environment_cause`]) is Baaz's: when
/// lending anything fixes it, the check runs once more; otherwise the
/// cause comes back as the third value, for the verdict and never for the
/// worker. Blocking.
pub(crate) fn run_task_check(dir: &std::path::Path, command: &str, lead: Option<&std::path::Path>) -> (bool, String, Option<String>) {
    baaz_core::checks::one_at_a_time(dir, || {
        let lend = || lead.map(|lead| baaz_core::worktrees::lend_dependencies(lead, dir)).unwrap_or_default();
        lend();
        let outcome = baaz_core::checks::run(dir, command, CHECK_DEADLINE);
        let Some(cause) = baaz_core::checks::environment_cause(&outcome) else { return (outcome.passed, outcome.tail, None) };
        crate::baaz_log!("orchestra: the check in {} could not run ({cause}); Baaz's, not the worker's", dir.display());
        if lend().is_empty() {
            return (false, outcome.tail, Some(cause));
        }
        let again = baaz_core::checks::run(dir, command, CHECK_DEADLINE);
        let cause = baaz_core::checks::environment_cause(&again);
        (again.passed, again.tail, cause)
    })
}

/// `git <args>` in `task`'s worktree: its trimmed output, `None` on a
/// failure. Blocking.
fn task_git(task: &Task, args: &[&str]) -> Option<String> {
    let folder = task.worktree.clone().unwrap_or_default();
    provider::env_path::background_git(std::path::Path::new(&folder), args).ok()?
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
}

/// The commits a writer made since its worktree was cut. Blocking.
fn commits_of(task: &Task) -> u32 {
    let base = task.base.clone().unwrap_or_else(|| "HEAD~1".into());
    task_git(task, &["rev-list", "--count", &format!("{base}..HEAD")]).and_then(|n| n.parse::<u32>().ok()).unwrap_or(0)
}

/// docs/90 2.7 (D6): a worker that ended a turn without `report` after
/// Baaz's prod. Its last reply (`reply`) is its report and goes through the
/// same check ([`judge`]); a writer with no commit stops instead, "Stopped
/// without reporting" — never read as Reported. `Some(task)` with the check
/// still to run (status Reported), or the settled task (Stopped). F-340: a
/// worker whose turns failed needs the person, with the reason, and a
/// reviewer that said nothing stopped: an empty reply was taken as its
/// report, and a review that never ran read "Passed". Blocking.
pub(crate) fn settle_unreported(mut task: Task, ended: Ended, at: i64) -> Task {
    task.prodded = None;
    if let Some(error) = ended.failed {
        task.verdict = Some(json!({"needs_you": format!("the worker's turns failed: {}", error.lines().next().unwrap_or_default())}));
        let _ = task.move_to(Status::NeedsYou, at);
        return task;
    }
    let reply = ended.reply.unwrap_or_default();
    let nothing = if task.role.writes() { (commits_of(&task) == 0).then_some("it stopped without calling report, and made no commit") } else { reply.trim().is_empty().then_some("it stopped without calling report, and said nothing") };
    if let Some(why) = nothing {
        let lines: Vec<Value> = task.criteria.iter().map(|c| core::criterion_line(c, None, None, None)).collect();
        task.verdict = Some(json!({"passed": false, "stopped_without_reporting": true, "failures": [why], "criteria": lines}));
        let _ = task.move_to(Status::Stopped, at);
        return task;
    }
    task.report = Some(json!({"result": reply, "criteria": [], "taken_from_reply": true}));
    let _ = task.move_to(Status::Reported, at);
    task
}

/// Whether a changed file is one the check itself runs from (flagged in
/// the verdict: a worker could make a check pass by editing it).
fn touches_check(check: &baaz_core::checks::Check, file: &str) -> bool {
    let baaz_core::checks::Check::Command(command) = check else { return false };
    let first = command.split_whitespace().next().unwrap_or_default();
    file == ".baaz/project.toml"
        || (["npm", "pnpm", "yarn", "bun"].contains(&first) && file == "package.json")
        || (first == "make" && file == "Makefile")
        || first.trim_start_matches("./") == file
}

/// A folded chain's title (docs/90 5.13): its steps in order of their
/// depth in the chain, tasks at the same depth (after the same step) named
/// once each, "A → B, C".
fn steps_title(members: &[&Task], depth_of: &dyn Fn(&Task) -> usize) -> String {
    let mut levels: Vec<(usize, Vec<&str>)> = Vec::new();
    for t in members {
        let depth = depth_of(t);
        let at = match levels.iter().position(|(d, _)| *d == depth) {
            Some(at) => at,
            None => {
                levels.push((depth, Vec::new()));
                levels.len() - 1
            }
        };
        if !levels[at].1.contains(&t.title.as_str()) {
            levels[at].1.push(t.title.as_str());
        }
    }
    levels.sort_by_key(|(depth, _)| *depth);
    levels.iter().map(|(_, titles)| titles.join(", ")).collect::<Vec<_>>().join(" → ")
}

/// `task_land`'s stop on the person's uncommitted files (docs/90 5.12,
/// F-129): the files, and the two ways on the lead offers the person.
pub(crate) fn land_overlap(task: &str, paths: &[String]) -> Value {
    json!({
        "task": task,
        "refused": format!("the person has uncommitted edits in files this task also changed: {}", paths.join(", ")),
        "overlapping": paths,
        "next": "Ask the person which they want (in your reply); never copy, apply or merge the change by hand.",
        "choices": [
            {"choice": "commit_or_stash_first", "say": format!("Commit or stash your own edits to {}, then I land the whole change.", paths.join(", ")), "then": format!("{} again with the same tasks", names::TASK_LAND)},
            {"choice": "land_without", "say": format!("Land the rest now and leave the worker's change to {} on its branch; your edits stay as they are.", paths.join(", ")), "then": {"tool": names::TASK_LAND, "tasks": [task], "skip_paths": paths}},
        ],
    })
}

/// The lead's wake-up: its tasks, each with its state and criteria.
pub(crate) fn wake_text(tasks: &[Task]) -> String {
    let mut out = String::from("From Baaz (not the user): your delegated tasks settled.\n");
    for task in tasks {
        out.push_str(&format!("\n- {} ({}, {}): {}", task.title, task.provider, task.role.as_str(), task.status.as_str()));
        if let Some(verdict) = &task.verdict {
            if let Some(lines) = verdict.get("criteria").and_then(Value::as_array) {
                for line in lines {
                    out.push_str(&format!("\n    · {} — {} ({})", line["criterion"].as_str().unwrap_or_default(), line["state"].as_str().unwrap_or_default(), line["by"].as_str().unwrap_or_default()));
                }
            }
            if let Some(failures) = verdict.get("failures").and_then(Value::as_array).filter(|f| !f.is_empty()) {
                out.push_str(&format!("\n    failed: {}", failures.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ")));
            }
            if let Some(environment) = verdict.get("environment").and_then(Value::as_str) {
                out.push_str(&format!("\n    not checked: {environment}"));
            }
        }
        if task.report.as_ref().is_some_and(|report| report["taken_from_reply"] == true) {
            out.push_str("\n    it did not call report: its last reply was taken as its report");
        }
    }
    out.push_str("\n\nSummarise for the person per criterion (what is proven, what is not), then land passed work with task_land if they asked for it (never by hand). If they want work that did not pass, task_land asks them on Baaz's card. A reviewer's findings go back to the writer with task_send, not into this folder; never edit a file the person has uncommitted changes in — have the writer change it on its branch and let task_land ask.");
    out
}

/// How a criterion will be proven, from its words (docs/85 14.4): a
/// command or test is the check's, a review the reviewer's, a taste the
/// person's; anything else is not proven.
pub(crate) fn proof_for(text: &str) -> Proof {
    let t = text.to_lowercase();
    if ["test", "build", "compile", "lint", "pass", "exit", "runs", "check"].iter().any(|w| t.contains(w)) {
        Proof::Check
    } else if ["review", "reviewer", "approved", "correct", "accurate"].iter().any(|w| t.contains(w)) {
        Proof::Reviewer
    } else if ["you", "the user", "i like", "looks", "feel"].iter().any(|w| t.contains(w)) {
        Proof::User
    } else {
        Proof::NotProven
    }
}

/// What a resumed worker is told after a restart (docs/85 14.1, 15.6):
/// never the original prompt again. A goal on a provider that holds it
/// natively gets its goal set again instead (docs/90 3.10).
pub(crate) const CONTINUE_TEXT: &str = "From Baaz (not the user): Baaz restarted while you were working. Continue from where you stopped.";

impl Harness {
    /// docs/85 14.1: the reconcile when the app opens — every pending
    /// outbox item is carried out again, a running task whose worker is not
    /// live is resumed from the provider's own files and told to continue,
    /// a waiting task whose links passed meanwhile starts, and task
    /// worktrees left behind are swept ([`sweep_task_worktrees`], docs/90
    /// 5.10). Off the UI thread for the read; never in a capture.
    pub(crate) fn reconcile_tasks_on_open(&mut self, cx: &mut Context<Self>) {
        if crate::runtime::captures() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    with_db(|conn| (crate::db::tasks::load_all(conn).unwrap_or_default(), crate::db::tasks::pending(conn).unwrap_or_default())).unwrap_or_default()
                })
                .await;
            let (tasks, pending) = read;
            // docs/90 5.10 (F-086): task worktrees earlier runs left locked go.
            let archived_leads: std::collections::HashSet<String> = this
                .update(cx, |this, cx| {
                    let list = this.session_list.read(cx);
                    tasks.iter().map(|t| t.lead_session.clone()).filter(|lead| list.overrides.get(lead).is_some_and(|meta| meta.archived)).collect()
                })
                .unwrap_or_default();
            let swept = tasks.clone();
            cx.background_spawn(async move { sweep_task_worktrees(&crate::store::support_dir(), &swept, &archived_leads) }).detach();
            if tasks.is_empty() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                // Every worker's row nests under its lead (docs/85 14.9).
                for task in &tasks {
                    if let Some(worker) = &task.worker_session {
                        let lead = task.lead_session.clone();
                        this.session_list.update(cx, |list, cx| list.set_worker_lead(worker, &lead, cx));
                    }
                }
                let live = |session: &str| this.registry.find_runtime(this.active.as_ref(), session, cx).is_some();
                let actions = core::reconcile(&tasks, &pending, &live);
                crate::baaz_log!("orchestra: reconcile on open: {} task(s), {} action(s)", tasks.len(), actions.len());
                for action in actions {
                    this.carry_out(action, &tasks, cx);
                }
            });
        })
        .detach();
    }

    fn carry_out(&mut self, action: core::Reconcile, tasks: &[Task], cx: &mut Context<Self>) {
        let find = |id: &str| tasks.iter().find(|t| t.id == id).cloned();
        let lead_mode = |this: &Self, task: &Task, cx: &gpui::App| {
            let parent = this.registry.find_runtime(this.active.as_ref(), &task.lead_session, cx).map(|rt| rt.read(cx).mode()).unwrap_or_default();
            worker_mode(task, parent).unwrap_or(aui_protocol::PermissionMode::DenyUnmatched)
        };
        match action {
            core::Reconcile::Replay(item) => {
                let Some(task) = find(&item.task_id) else { return };
                match item.effect {
                    Effect::Start { .. } if task.status == Status::Queued => {
                        let (mode, root) = (lead_mode(self, &task, cx), self.session_workspace(&task.lead_session, cx));
                        self.start_worker(task, mode, root, cx);
                    }
                    Effect::Start { .. } => {}
                    Effect::Check => self.check_task(task, cx),
                    Effect::WakeLead { lead_session } => {
                        let mine: Vec<Task> = tasks.iter().filter(|t| t.lead_session == lead_session).cloned().collect();
                        self.wake_lead(&lead_session, &mine, cx);
                    }
                    Effect::Send { text } => {
                        if let Some(worker) = task.worker_session.clone() {
                            let _ = self.deliver_from(&task.lead_session, &worker, &text, cx);
                        }
                    }
                    Effect::Stop => {}
                }
                let id = item.id;
                cx.background_spawn(async move {
                    with_db(move |conn| crate::db::tasks::mark_done(conn, id).ok());
                })
                .detach();
            }
            core::Reconcile::Resume { task_id } => {
                let Some(task) = find(&task_id) else { return };
                let Some(worker) = task.worker_session.clone() else { return };
                let mode = lead_mode(self, &task, cx);
                self.run_on_main(cx, move |this, window, cx| {
                    this.reopen_worker(&worker, mode, move |this, resumed, cx| match resumed {
                        Ok(session) => {
                            this.registry.orchestra.workers.insert(session.clone(), task.id.clone());
                            this.terminal_service.set_worker_lead(&session, Some(&task.lead_session));
                            if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &session, cx) {
                                runtime.update(cx, |rt, cx| rt.send_or_queue(CONTINUE_TEXT.to_owned(), cx));
                            }
                        }
                        Err(why) => {
                            crate::baaz_log!("orchestra: {} could not resume ({why}); it needs the person", task.id);
                            let mut task = task;
                            let _ = task.move_to(Status::NeedsYou, now());
                            task.verdict = Some(json!({"needs_you": format!("the worker could not resume after a restart: {why}")}));
                            cx.background_spawn(async move {
                                with_db(move |conn| crate::db::tasks::save(conn, &task).ok());
                            })
                            .detach();
                        }
                    }, window, cx);
                });
            }
            core::Reconcile::Release { task_id } => {
                let Some(mut task) = find(&task_id) else { return };
                if task.move_to(Status::Queued, now()).is_err() {
                    return;
                }
                let (mode, root) = (lead_mode(self, &task, cx), self.session_workspace(&task.lead_session, cx));
                let saved = task.clone();
                cx.background_spawn(async move {
                    with_db(move |conn| crate::db::tasks::save_with(conn, &saved, Some(&Effect::Start { generation: saved.generation })).ok());
                })
                .detach();
                self.start_worker(task, mode, root, cx);
            }
        }
    }
}

/// docs/90 2.7: a task Baaz stopped because its worker stopped without
/// reporting (and, a writer, made no commit).
pub(crate) fn stopped_without_reporting(task: &Task) -> bool {
    task.status == Status::Stopped && task.verdict.as_ref().is_some_and(|verdict| verdict["stopped_without_reporting"] == true)
}

/// The nudge a quiet worker gets (docs/85 14.7).
pub(crate) const NUDGE_TEXT: &str = "From Baaz (not the user): you have been quiet for a while. If your task is done, commit and call report; if you are blocked, call escalate; otherwise carry on.";

impl Harness {
    /// docs/85 14.7: the stall rules over every running task's worker at
    /// `now` (ms): nudge after 10 quiet minutes, interrupt and resend the
    /// nudge after 5 more, then the task needs the person and its lead is
    /// woken. docs/90 2.7: a worker with no turn in flight has ended its
    /// turn without `report` — it is prodded at once, and after it answers
    /// and stops again its last reply is its report ([`core::idle_step`],
    /// [`settle_unreported`]). Run once a minute while the window lives.
    pub(crate) fn stall_tick(&mut self, now: i64, cx: &mut Context<Self>) {
        let workers: Vec<(String, String)> = self.registry.orchestra.workers.iter().map(|(w, t)| (w.clone(), t.clone())).collect();
        if workers.is_empty() {
            return;
        }
        let heard: Vec<(String, i64, Option<Ended>)> = workers
            .iter()
            .filter_map(|(w, _)| {
                let rt = self.registry.find_runtime(self.active.as_ref(), w, cx)?;
                let rt = rt.read(cx);
                // `Some` when no turn is in flight: the turn ended.
                let idle = (!rt.is_sending()).then(|| Ended {
                    reply: rt.last_assistant_text(),
                    failed: self.session_list.read(cx).overrides.get(w).and_then(|meta| meta.last_error.clone()),
                });
                Some((w.clone(), rt.last_event_ms, idle))
            })
            .collect();
        cx.spawn(async move |this, cx| {
            let steps = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut out = Vec::new();
                        for (worker, last, idle) in heard {
                            let Some(mut task) = crate::db::tasks::for_worker(conn, &worker).ok().flatten() else { continue };
                            if task.status != Status::Running || task.watched {
                                continue;
                            }
                            let step = match idle {
                                Some(ended) => match core::idle_step(task.prodded, last) {
                                    core::IdleStep::Wait => continue,
                                    core::IdleStep::Prod => {
                                        task.prodded = Some(now);
                                        Tick::Prod
                                    }
                                    core::IdleStep::Settle => {
                                        task = settle_unreported(task, ended, now);
                                        Tick::Settle
                                    }
                                },
                                None => {
                                    let step = core::stall_step(now, last, task.stall);
                                    match step {
                                        core::StallStep::Wait => continue,
                                        core::StallStep::Reset => task.stall = None,
                                        core::StallStep::Nudge => task.stall = Some((1, now)),
                                        core::StallStep::Interrupt => task.stall = Some((2, now)),
                                        core::StallStep::NeedsYou => {
                                            task.stall = None;
                                            let _ = task.move_to(Status::NeedsYou, now);
                                            task.verdict = Some(json!({"needs_you": "the worker went quiet: nudged, then interrupted, and still nothing"}));
                                        }
                                    }
                                    Tick::Stall(step)
                                }
                            };
                            let effect = (task.status == Status::Reported).then_some(Effect::Check);
                            let _ = crate::db::tasks::save_with(conn, &task, effect.as_ref());
                            out.push((worker, step, task));
                        }
                        out
                    })
                    .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let leads: std::collections::HashSet<String> = steps.iter().map(|(_, _, t)| t.lead_session.clone()).collect();
                for lead in leads {
                    this.refresh_workers(&lead, cx);
                }
                for (worker, step, task) in steps {
                    let runtime = this.registry.find_runtime(this.active.as_ref(), &worker, cx);
                    match (step, runtime) {
                        (Tick::Prod, Some(rt)) => rt.update(cx, |rt, cx| rt.send_or_queue(core::UNREPORTED_TEXT.to_owned(), cx)),
                        (Tick::Settle, _) if task.status == Status::Reported => {
                            crate::baaz_log!("orchestra: {} stopped without report twice; its last reply is its report", task.id);
                            this.check_task(task, cx);
                        }
                        (Tick::Settle, _) => {
                            crate::baaz_log!("orchestra: {} stopped without reporting (no commit)", task.id);
                            this.task_settled(task, cx);
                        }
                        (Tick::Stall(core::StallStep::Nudge), Some(rt)) => rt.update(cx, |rt, cx| rt.send_or_queue(NUDGE_TEXT.to_owned(), cx)),
                        (Tick::Stall(core::StallStep::Interrupt), Some(rt)) => rt.update(cx, |rt, cx| {
                            rt.interrupt(cx);
                            rt.send_or_queue(NUDGE_TEXT.to_owned(), cx);
                        }),
                        (Tick::Stall(core::StallStep::NeedsYou), _) => this.task_settled(task, cx),
                        _ => {}
                    }
                }
            });
        })
        .detach();
    }
}

/// Why `task` came back with work that did not pass, when it did: a judged
/// change on a branch of its own, waiting on the person.
fn unproven_why(task: &core::Task) -> Option<String> {
    let verdict = task.verdict.as_ref()?;
    if task.status != Status::NeedsYou || task.worktree.is_none() || verdict["commits"].as_u64().unwrap_or(0) == 0 {
        return None;
    }
    if let (Some(check), Some(cause)) = (verdict["check"].as_str(), verdict["cause"].as_str()) {
        return Some(format!("The check ({check}) could not run here: {cause}"));
    }
    let mut why: Vec<String> = verdict["failures"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    // The last line a failed check printed is what went wrong in it.
    why.extend(verdict["tail"].as_str().and_then(|tail| tail.lines().rev().map(str::trim).find(|line| !line.is_empty())).map(str::to_owned));
    Some(if why.is_empty() { "Its check did not pass.".to_owned() } else { why.join(". ") })
}

/// How a worker's last turn ended: its last words, and why it failed when
/// it did.
#[derive(Default)]
pub(crate) struct Ended {
    /// The last text it wrote.
    pub reply: Option<String>,
    /// The turn's error.
    pub failed: Option<String>,
}

/// What one [`Harness::stall_tick`] did for one worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tick {
    /// Its turn ended with no report: prodded (docs/90 2.7).
    Prod,
    /// It ended again after the prod: its reply is its report, or it stopped.
    Settle,
    /// The quiet rules (docs/85 14.7) for a turn still in flight.
    Stall(core::StallStep),
}

impl Harness {
    /// F-199: work that came back without passing its check (the check's own
    /// tool is missing here, say) lands when the person says so on Baaz's
    /// card in the lead's session, whatever its mode: an agent's word is not
    /// enough for it. Answers the tasks of `ids` they said yes to; with none
    /// to ask about, none.
    fn ask_unproven(&mut self, lead: String, ids: Vec<String>, cx: &mut Context<Self>) -> gpui::Task<Result<Vec<String>, String>> {
        cx.spawn(async move |this, cx| {
            let mine = lead.clone();
            let unproven = cx
                .background_spawn(async move {
                    with_db(move |conn| ids.iter().filter_map(|id| crate::db::tasks::load(conn, id).ok().flatten()).filter(|task| task.lead_session == mine).filter_map(|task| unproven_why(&task).map(|why| (task, why))).collect::<Vec<_>>()).unwrap_or_default()
                })
                .await;
            let mut taken = Vec::new();
            for (task, why) in unproven {
                let (tx, rx) = futures::channel::oneshot::channel();
                let title = task.title.clone();
                let _ = this.update(cx, |this, cx| {
                    if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &lead, cx) {
                        runtime.update(cx, |rt, cx| rt.ask_unproven(&title, why, Box::new(move |answer| drop(tx.send(answer))), cx));
                    }
                });
                match rx.await {
                    Ok(Ok(())) => taken.push(task.id),
                    Ok(Err(no)) => return Err(no),
                    Err(_) => return Err("the session that asked is closed".to_owned()),
                }
            }
            Ok(taken)
        })
    }

    /// `task_land` (docs/85 14.8): the caller's passed tasks (watched
    /// sessions included) land in the caller's own folder one at a time,
    /// with its check after each ([`baaz_core::land`]). A land that would
    /// touch the person's uncommitted files stops with them and the two
    /// ways on; `skip_paths` takes the second (docs/90 5.12, F-129).
    fn task_land_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let ids = texts(&call.params, "tasks");
        let skip = texts(&call.params, "skip_paths");
        if ids.is_empty() {
            return call.answer(Err(refuse(Refusal::new(Code::BadArgument, "name the tasks to land"))));
        }
        let lead = call.session.clone();
        let root = self.session_workspace(&lead, cx);
        let agreed = self.project_check(lead.clone(), std::path::PathBuf::from(&root), cx);
        let taken = self.ask_unproven(lead.clone(), ids.clone(), cx);
        // The Workers block says landed once the tasks do (F-252).
        let (saved, when_saved) = futures::channel::oneshot::channel::<()>();
        let block = lead.clone();
        cx.spawn(async move |this, cx| {
            if when_saved.await.is_ok() {
                let _ = this.update(cx, |this, cx| this.refresh_workers(&block, cx));
            }
        })
        .detach();
        cx.background_spawn(async move {
            let taken = match taken.await {
                Ok(taken) => taken,
                Err(why) => return call.answer(Err(refuse(Refusal::new(Code::WrongState, format!("nothing was landed: {why}"))))),
            };
            // docs/90 12.9: the check after each land is the project's.
            let check = match agreed.await {
                Ok(check) => check,
                Err(why) => return call.answer(Err(refuse(Refusal::new(Code::WrongState, format!("nothing was landed: {why}. Ask them, then land again"))))),
            };
            let (ids2, lead2) = (ids.clone(), lead.clone());
            let tasks = with_db(move |conn| ids2.iter().map(|id| crate::db::tasks::load(conn, id).ok().flatten().ok_or_else(|| id.clone())).collect::<Vec<_>>()).unwrap_or_default();
            let mut items = Vec::new();
            let mut found = Vec::new();
            for task in tasks {
                let task = match task {
                    Ok(task) => task,
                    Err(id) => return call.answer(Err(refuse(Refusal::new(Code::NotFound, format!("no task {id}"))))),
                };
                if task.lead_session != lead2 {
                    return call.answer(Err(refuse(Refusal::new(Code::NotYours, format!("task {} is another session's", task.id)))));
                }
                let ready = taken.contains(&task.id) || task.status == Status::Passed || (task.watched && matches!(task.status, Status::Reported | Status::Passed));
                if !ready {
                    return call.answer(Err(refuse(Refusal::new(Code::WrongState, format!("task {} is {}; passed work lands, and work that came back without passing when the person says yes on Baaz's card", task.id, task.status.as_str())))));
                }
                let Some(folder) = task.worktree.clone() else {
                    return call.answer(Err(refuse(Refusal::new(Code::WrongState, format!("task {} has no branch of its own to land (it worked in the project folder)", task.id)))));
                };
                let worktree = baaz_core::worktrees::by_path(&crate::store::support_dir(), std::path::Path::new(&folder));
                let branch = worktree.as_ref().map(|w| w.branch.clone()).or_else(|| baaz_core::git_ops::read_tree(std::path::Path::new(&folder)).map(|g| g.branch)).unwrap_or_default();
                items.push(baaz_core::land::Item { task_id: task.id.clone(), branch, base: task.base.clone(), worktree, accepted: taken.contains(&task.id) });
                found.push(task);
            }
            let root_path = std::path::Path::new(&root);
            // A check Baaz found by itself whose tool is not on this Mac
            // would refuse every land (F-251): each task passed its own.
            let missing = baaz_core::checks::missing_tool(&check, root_path);
            let check = if missing.is_some() { baaz_core::checks::Check::Parse } else { check };
            let steps = baaz_core::land::land_skipping(&crate::store::support_dir(), root_path, &items, &skip, &check, CHECK_DEADLINE);
            let landed: Vec<String> = steps.iter().filter_map(|s| match s { baaz_core::land::Step::Landed { task_id, .. } | baaz_core::land::Step::LandedWithout { task_id, .. } => Some(task_id.clone()), _ => None }).collect();
            let at = now();
            let unproven = taken.clone();
            with_db(move |conn| {
                for mut task in found.into_iter().filter(|t| landed.contains(&t.id)) {
                    if task.watched && task.status == Status::Reported || taken.contains(&task.id) {
                        task.status = Status::Passed;
                    }
                    let _ = task.move_to(Status::Landed, at);
                    let _ = crate::db::tasks::save(conn, &task);
                }
            });
            let _ = saved.send(());
            let rows: Vec<Value> = steps
                .iter()
                .map(|step| match step {
                    baaz_core::land::Step::Landed { task_id, branch, saved } if unproven.contains(task_id) => {
                        json!({"task": task_id, "landed": branch, "saved_as": saved, "note": "the person landed it though its check had not passed; say so, and never call it checked"})
                    }
                    baaz_core::land::Step::Landed { task_id, branch, saved } => json!({"task": task_id, "landed": branch, "saved_as": saved}),
                    baaz_core::land::Step::LandedWithout { task_id, branch, saved, skipped } => json!({"task": task_id, "landed": branch, "saved_as": saved, "left_on_branch": skipped, "note": format!("landed without {}: the worker's change to those files stays on {branch}; the person's edits there are untouched", skipped.join(", "))}),
                    baaz_core::land::Step::Overlap { task_id, paths } => land_overlap(task_id, paths),
                    baaz_core::land::Step::Conflict { task_id, files } => json!({"task": task_id, "conflict": files, "note": "stopped; nothing was resolved and the change stays on the task's branch. Ask the person how to go on; never apply it by hand"}),
                    baaz_core::land::Step::CheckFailed { task_id, tail, kept } if kept.is_empty() => json!({"task": task_id, "check_failed": check.describe(), "tail": tail}),
                    baaz_core::land::Step::CheckFailed { task_id, tail, kept } => json!({"task": task_id, "check_failed": check.describe(), "tail": tail, "edited_meanwhile": kept, "note": "nothing was committed. The person edited these files while the check ran, so they were left as they are, with the task's change still in them. Tell the person"}),
                    baaz_core::land::Step::Refused { task_id, why } => json!({"task": task_id, "refused": why}),
                })
                .collect();
            let mut answer = json!({"steps": rows, "check": check.describe()});
            if let Some(tool) = missing {
                answer["check_note"] = json!(format!("{tool} is not installed here, so the project's own tests did not run after the land; say so"));
            }
            call.answer(Ok(answer));
        })
        .detach();
    }
}

impl Harness {
    /// docs/85 14.9: the Workers block's ↗ — the worker opens beside its
    /// lead in the right pane (its own view and composer); the person stays
    /// on the lead. A folded chain's row names its last step (5.5, 5.13),
    /// so that is the one that opens.
    ///
    /// docs/90 5.17 (F-135): a finished worker's runtime was released
    /// ([`Self::release_ended_workers`]), so it is reopened from its record
    /// first — resumed in the background as the sidebar reopens a finished
    /// session, in the mode its task gave it — and opens beside once it
    /// lands. Nothing to reopen (no record) says so in a toast.
    pub(crate) fn open_worker_beside(&mut self, worker: &str, cx: &mut Context<Self>) {
        if self.registry.parked(worker).is_some() {
            self.show_worker_beside(worker, cx);
            return;
        }
        if !self.session_list.read(cx).provider_sessions.contains_key(worker) {
            crate::baaz_log!("orchestra: worker {worker} has no record; nothing to open beside");
            self.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't open the worker", "Baaz has no record of its session.", cx));
            return;
        }
        crate::baaz_log!("orchestra: worker {worker} is not live; reopening it to open beside");
        // The ↗ is on the lead's Workers block: the lead is the open session.
        let (lead, parent) = self
            .active
            .as_ref()
            .map(|lead| (lead.read(cx).rt(cx).session_id.clone(), lead.read(cx).rt(cx).mode()))
            .unwrap_or_default();
        let key = worker.to_owned();
        let worker = worker.to_owned();
        cx.spawn(async move |this, cx| {
            let task = cx
                .background_spawn(async move {
                    with_db(move |conn| crate::db::tasks::for_lead(conn, &lead).unwrap_or_default())
                        .unwrap_or_default()
                        .into_iter()
                        .find(|task| task.worker_session.as_deref() == Some(key.as_str()))
                })
                .await;
            let mode = task.map_or(parent, |task| worker_mode(&task, parent).unwrap_or(aui_protocol::PermissionMode::DenyUnmatched));
            let _ = this.update(cx, |this, cx| {
                this.run_on_main(cx, move |this, window, cx| {
                    this.reopen_worker(&worker, mode, |this, reopened, cx| match reopened {
                        Ok(id) => {
                            if let Some(provider) = this.registry.parked(&id).map(|view| view.read(cx).rt(cx).provider_kind()) {
                                // A provider that pages its history (Muse)
                                // resumes without it: it pages in now.
                                if provider.has(provider::ProviderTrait::PagesHistory) {
                                    if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &id, cx) {
                                        runtime.update(cx, |rt, cx| rt.backfill_lane(cx));
                                    }
                                }
                            }
                            this.show_worker_beside(&id, cx);
                        }
                        Err(why) => {
                            crate::baaz_log!("orchestra: a finished worker did not reopen ({why})");
                            this.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't open the worker", why, cx));
                        }
                    }, window, cx);
                });
            });
        })
        .detach();
    }

    /// [`Self::open_worker_beside`] for a worker whose view is live.
    fn show_worker_beside(&mut self, worker: &str, cx: &mut Context<Self>) {
        let Some(view) = self.registry.parked(worker) else { return };
        // The task's title, from the lead's Workers block; else the row's.
        let from_block = self
            .active
            .as_ref()
            .and_then(|lead| lead.read(cx).rt(cx).workers.iter().find(|row| row.id.as_ref() == worker).map(|row| row.title.to_string()));
        let title = from_block
            .or_else(|| self.session_list.read(cx).sessions.iter().find(|row| row.id == worker).map(|row| row.label.clone()))
            .unwrap_or_else(|| "Worker".into());
        self.right_pane.update(cx, |pane, _| pane.worker = Some((view, title)));
        let kind = crate::layout::right_kind(crate::layout::Layout::get(cx));
        self.open_right_on(kind, cx);
        // The pane draws the worker on its next refresh.
        self.refresh_right_now(cx);
    }

    /// docs/85 14.9: push a lead's Workers block (and, once its tasks
    /// settle, their per-criterion summary) from its task rows.
    pub(crate) fn refresh_workers(&mut self, lead: &str, cx: &mut Context<Self>) {
        let lead = lead.to_owned();
        cx.spawn(async move |this, cx| {
            let key = lead.clone();
            let tasks = cx.background_spawn(async move { with_db(move |conn| crate::db::tasks::for_lead(conn, &key).unwrap_or_default()).unwrap_or_default() }).await;
            let _ = this.update(cx, |this, cx| {
                let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &lead, cx) else { return };
                let waiting = this.workers_waiting(&tasks, cx);
                let live = this.workers_live(&tasks, cx);
                let (rows, summary) = workers_view(&tasks, now(), &waiting, &live);
                runtime.update(cx, |rt, cx| rt.set_workers(rows, summary, cx));
            });
        })
        .detach();
    }
}

impl Harness {
    /// docs/90 1.6 (F-073, F-086): what each running task's worker is
    /// waiting on the person for, read from the worker's own runtime (its
    /// pending card or tap, [`crate::session::SessionRuntime::row_pending`]):
    /// worker session id → the approval's headline. No state of its own.
    pub(crate) fn workers_waiting(&self, tasks: &[Task], cx: &gpui::App) -> HashMap<String, String> {
        tasks
            .iter()
            .filter(|task| task.status == Status::Running)
            .filter_map(|task| {
                let worker = task.worker_session.as_ref()?;
                let runtime = self.registry.find_runtime(self.active.as_ref(), worker, cx)?;
                let (approval, question) = runtime.read(cx).row_pending();
                Some((worker.clone(), approval.or(question)?))
            })
            .collect()
    }

    /// docs/90 5.5: each running task's worker as its runtime is now —
    /// starting (no output yet), working or idle — by worker session id.
    /// No state of its own.
    pub(crate) fn workers_live(&self, tasks: &[Task], cx: &gpui::App) -> HashMap<String, WorkerLive> {
        tasks
            .iter()
            .filter(|task| task.status == Status::Running)
            .filter_map(|task| {
                let worker = task.worker_session.as_ref()?;
                let runtime = self.registry.find_runtime(self.active.as_ref(), worker, cx)?;
                Some((worker.clone(), worker_live(runtime.read(cx))))
            })
            .collect()
    }

    /// docs/90 5.5 (rule 36): every lead whose Workers block has a row
    /// still going re-reads it, so each row's minutes count from its
    /// worker's start. Run from the minute tick.
    pub(crate) fn refresh_live_workers(&mut self, cx: &mut Context<Self>) {
        let leads: Vec<String> = self
            .registry
            .runtimes(self.active.as_ref(), cx)
            .into_iter()
            .map(|rt| rt.read(cx))
            .filter(|rt| rt.workers.iter().any(|row| !row.state.settled()))
            .map(|rt| rt.session_id.clone())
            .collect();
        for lead in leads {
            self.refresh_workers(&lead, cx);
        }
    }

    /// docs/90 5.5 (F-084): the person pressed Stop in a worker: its task
    /// stops exactly as `task_stop` stops it (the same transition and
    /// `Effect::Stop`), its waiting cards are withdrawn from its lead and
    /// itself, and the lead is settled ([`Self::task_settled`]). A session
    /// that is no task's worker, or whose task already ended, is left.
    pub(crate) fn worker_stopped_by_person(&mut self, worker: &str, cx: &mut Context<Self>) {
        if !self.registry.orchestra.workers.contains_key(worker) {
            return;
        }
        let worker = worker.to_owned();
        cx.spawn(async move |this, cx| {
            let stopped = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut task = crate::db::tasks::for_worker(conn, &worker).ok().flatten()?;
                        // A task that needs the person stops too; one that
                        // passed, failed, stopped or landed is over.
                        if matches!(task.status, Status::Passed | Status::Failed | Status::Stopped | Status::Landed) || task.move_to(Status::Stopped, now()).is_err() {
                            return None;
                        }
                        crate::db::tasks::save_with(conn, &task, Some(&Effect::Stop)).ok()?;
                        Some(task)
                    })
                    .flatten()
                })
                .await;
            let Some(task) = stopped else { return };
            let _ = this.update(cx, |this, cx| {
                crate::baaz_log!("orchestra: {} stopped by the person in its worker", task.id);
                this.withdraw_task_cards(&task, cx);
                this.refresh_workers(&task.lead_session, cx);
                this.task_settled(task, cx);
            });
        })
        .detach();
    }

    /// docs/90 5.5 (P2-11): a stopped task's pending cards settle as not
    /// needed — its escalation cards in its lead and its worker, and the
    /// worker's parked approvals (the Needs you of docs/90 1.6), which
    /// re-read its lead's Workers row and its own sidebar row as they go.
    /// Run before the worker is interrupted or released.
    fn withdraw_task_cards(&mut self, task: &Task, cx: &mut Context<Self>) {
        for session in [Some(task.lead_session.clone()), task.worker_session.clone()].into_iter().flatten() {
            if let Some(runtime) = self.registry.find_runtime(self.active.as_ref(), &session, cx) {
                runtime.update(cx, |rt, cx| rt.withdraw_escalations_of(&task.id, cx));
            }
        }
        if let Some(runtime) = task.worker_session.as_deref().and_then(|worker| self.registry.find_runtime(self.active.as_ref(), worker, cx)) {
            runtime.update(cx, |rt, cx| rt.withdraw_taps_of_stopped_task(cx));
        }
    }

    /// docs/90 1.6: a worker's approvals moved — its lead's Workers row
    /// re-reads them. The lead is the one whose block lists the worker.
    pub(crate) fn worker_attention_changed(&mut self, worker: &str, cx: &mut Context<Self>) {
        if !self.registry.orchestra.workers.contains_key(worker) {
            return;
        }
        let lead = self
            .registry
            .runtimes(self.active.as_ref(), cx)
            .into_iter()
            .find(|rt| rt.read(cx).workers.iter().any(|row| row.id.as_ref() == worker))
            .map(|rt| rt.read(cx).session_id.clone());
        if let Some(lead) = lead {
            self.refresh_workers(&lead, cx);
        }
    }
}

/// A worker as its runtime is now (docs/90 5.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkerLive {
    /// Open, but nothing of its own yet: a slow lane still opening (F-112).
    Starting,
    /// A turn is running.
    Working,
    /// Its turn ended and it has not reported.
    Idle,
}

/// [`WorkerLive`] for a worker's runtime.
pub(crate) fn worker_live(rt: &crate::session::SessionRuntime) -> WorkerLive {
    if rt.last_assistant_text().is_none() && rt.session().is_none_or(|session| !session.turns.iter().any(|turn| !turn.blocks().is_empty())) {
        WorkerLive::Starting
    } else if rt.working() {
        WorkerLive::Working
    } else {
        WorkerLive::Idle
    }
}

/// `4m`, `1h 2m`: whole minutes from `start` to `now` (ms).
fn minutes_words(start: i64, now: i64) -> String {
    let m = (now - start).max(0) / 60_000;
    if m < 60 {
        format!("{m}m")
    } else {
        format!("{}h {}m", m / 60, m % 60)
    }
}

/// A lead's tasks as the Workers block and the summary card show them.
/// `waiting`: a running worker waiting on the person, by worker session id,
/// with what it waits for ([`Harness::workers_waiting`]) — its row reads
/// Needs you with the tool in place of the clock (docs/90 1.6). `live`: a
/// running worker's runtime ([`Harness::workers_live`]) — starting or idle
/// reads so beside its minutes (docs/90 5.5). Minutes count from each
/// task's `started_at` to `now`, so the block ticks with every refresh
/// (rule 36); a settled task's (ended, or needing the person) stop at its
/// `updated_at`. A chain (tasks
/// linked by `after`) whose every task ended — passed, failed, stopped or
/// landed — folds to one row, "A → B → C" (D32). A step stopped before it
/// started (one the lead replaced) is not part of that row, and tasks after
/// the same step are siblings, named once: "A → B, C" (docs/90 5.13).
pub(crate) fn workers_view(tasks: &[Task], now: i64, waiting: &HashMap<String, String>, live: &HashMap<String, WorkerLive>) -> (Vec<aui::transcript::WorkerRow>, Vec<aui::transcript::CriteriaTask>) {
    use aui::transcript::{CriteriaTask, CriterionLine, CriterionState, WorkerRow, WorkerState};
    let label = |provider: &str| crate::providers::ProviderId::parse_known(provider).map(|p| p.label().to_owned()).unwrap_or_else(|| provider.to_owned());
    let state_of = |t: &Task| match t.status {
        Status::Waiting => WorkerState::Waiting,
        Status::Queued => WorkerState::Starting,
        Status::Running => WorkerState::Running,
        Status::Reported | Status::Checking => WorkerState::Checking,
        Status::Passed => WorkerState::Passed,
        Status::Failed => WorkerState::Failed,
        Status::NeedsYou => WorkerState::NeedsYou,
        Status::Stopped => WorkerState::Stopped,
        Status::Landed => WorkerState::Landed,
    };
    let row_of = |t: &Task| {
        let state = state_of(t);
        // A settled task's clock stopped when it settled (F-084: a stopped
        // worker's minutes kept growing).
        let end = if t.status.settled() { t.updated_at.min(now) } else { now };
        let elapsed = t.started_at.map(|at| minutes_words(at, end)).unwrap_or_default();
        let worker = t.worker_session.as_ref();
        let asked = worker.and_then(|worker| waiting.get(worker)).filter(|_| t.status == Status::Running);
        let (state, elapsed) = match asked {
            Some(what) => (WorkerState::NeedsYou, if elapsed.is_empty() { what.clone() } else { format!("{what} · {elapsed}") }),
            // docs/90 2.7: never read as a report it did not make.
            None if stopped_without_reporting(t) => (state, "without reporting".to_owned()),
            None => match worker.and_then(|worker| live.get(worker)).filter(|_| t.status == Status::Running) {
                Some(WorkerLive::Starting) => (WorkerState::Starting, elapsed),
                Some(WorkerLive::Idle) => (state, if elapsed.is_empty() { "idle".to_owned() } else { format!("idle · {elapsed}") }),
                _ => (state, elapsed),
            },
        };
        WorkerRow { id: t.worker_session.clone().unwrap_or_default().into(), title: t.title.clone().into(), provider: label(&t.provider).into(), state, elapsed: elapsed.into(), tasks: Vec::new() }
    };
    // Chains: each task's chain is its first `after` link's, back to a task
    // with none; a chain is drawn where its last task stands.
    let head_of = |t: &Task| -> String {
        let mut at = t;
        for _ in 0..tasks.len() {
            match at.after.first().and_then(|id| tasks.iter().find(|p| &p.id == id)) {
                Some(prev) => at = prev,
                None => break,
            }
        }
        at.id.clone()
    };
    // How many `after` links back to its chain's head (siblings share it).
    let depth_of = |t: &Task| -> usize {
        let mut at = t;
        let mut depth = 0;
        for _ in 0..tasks.len() {
            match at.after.first().and_then(|id| tasks.iter().find(|p| &p.id == id)) {
                Some(prev) => (at, depth) = (prev, depth + 1),
                None => break,
            }
        }
        depth
    };
    let mut chains: Vec<(String, Vec<&Task>)> = Vec::new();
    for t in tasks {
        let head = head_of(t);
        match chains.iter_mut().find(|(h, _)| *h == head) {
            Some((_, members)) => members.push(t),
            None => chains.push((head, vec![t])),
        }
    }
    let mut rows = Vec::new();
    for (_, members) in chains {
        // Finished: every step is over. One that needs the person is not —
        // its own row says which step asks.
        let finished = members.len() > 1 && members.iter().all(|t| matches!(t.status, Status::Passed | Status::Failed | Status::Stopped | Status::Landed));
        if !finished {
            rows.extend(members.iter().map(|t| row_of(t)));
            continue;
        }
        // One line for the finished chain: its steps, its providers, the
        // state that matters most, and its whole time. A step stopped
        // before it ever started was replaced, not run (docs/90 5.13,
        // F-130): it is none of these.
        let ran: Vec<&Task> = members.iter().copied().filter(|t| !(t.status == Status::Stopped && t.started_at.is_none())).collect();
        let members = if ran.is_empty() { members } else { ran };
        let last = members.last().expect("a chain has a task");
        let worst = [Status::Failed, Status::Stopped].into_iter().find(|s| members.iter().any(|t| t.status == *s));
        let state = worst.map_or_else(|| state_of(last), |s| state_of(&Task { status: s, ..(*last).clone() }));
        let mut providers: Vec<String> = Vec::new();
        for t in &members {
            let name = label(&t.provider);
            if !providers.contains(&name) {
                providers.push(name);
            }
        }
        let start = members.iter().filter_map(|t| t.started_at).min();
        let end = members.iter().map(|t| t.updated_at).max().unwrap_or(now);
        rows.push(WorkerRow {
            id: last.worker_session.clone().unwrap_or_default().into(),
            title: steps_title(&members, &depth_of).into(),
            provider: providers.join(" · ").into(),
            state,
            elapsed: start.map(|at| minutes_words(at, end)).unwrap_or_default().into(),
            tasks: members.iter().map(|t| state_of(t)).collect(),
        });
    }
    let summary = tasks
        .iter()
        .filter_map(|t| {
            let lines = t.verdict.as_ref()?.get("criteria")?.as_array()?;
            let lines = lines
                .iter()
                .map(|l| CriterionLine {
                    text: l["criterion"].as_str().unwrap_or_default().to_owned().into(),
                    state: match l["state"].as_str().unwrap_or_default() {
                        "met" => CriterionState::Met,
                        "not met" => CriterionState::NotMet,
                        "for you to judge" => CriterionState::YourCall,
                        _ => CriterionState::NotProven,
                    },
                    by: l["by"].as_str().unwrap_or_default().to_owned().into(),
                })
                .collect();
            Some(CriteriaTask { title: t.title.clone().into(), provider: label(&t.provider).into(), lines })
        })
        .collect();
    (rows, summary)
}

impl Harness {
    /// docs/85 14.9: a worker whose task settled was sent a new message by
    /// the person — a comment on its diff becomes a fix: the task runs
    /// again (its fix-up count and verdict start over), and Baaz checks it
    /// again when it reports. A running task is left as it is.
    pub(crate) fn reopen_for_fix(&mut self, worker: &str, cx: &mut Context<Self>) {
        let worker = worker.to_owned();
        cx.spawn(async move |this, cx| {
            let reopened = cx
                .background_spawn(async move {
                    with_db(move |conn| {
                        let mut task = crate::db::tasks::for_worker(conn, &worker).ok().flatten()?;
                        if !matches!(task.status, Status::Passed | Status::Failed | Status::NeedsYou) {
                            return None;
                        }
                        task.move_to(Status::Running, now()).ok()?;
                        task.fixups = 0;
                        task.verdict = None;
                        task.report = None;
                        task.prodded = None;
                        crate::db::tasks::save(conn, &task).ok()?;
                        Some(task)
                    })
                    .flatten()
                })
                .await;
            if let Some(task) = reopened {
                crate::baaz_log!("orchestra: {} reopened for a fix", task.id);
                let _ = this.update(cx, |this, cx| this.refresh_workers(&task.lead_session, cx));
            }
        })
        .detach();
    }
}

impl Harness {
    /// `workers-fixture:<running|settled>` (docs/85 14.9 captures): the open
    /// session as a lead of three fixture workers — their rows nested under
    /// it in the sidebar (local rows; nothing runs), its Workers block, and
    /// (settled) the per-criterion summary. No task row is written.
    #[cfg(feature = "probe")]
    pub(crate) fn step_workers_fixture(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        // `needs-you` (docs/90 1.6): the running fixture with the reviewer
        // waiting on an approval, as its runtime would report it.
        let (settled, asking) = match rest.trim() {
            "" | "running" => (false, false),
            "settled" => (true, false),
            "needs-you" => (false, true),
            other => return Err(format!("workers-fixture: `{other}` is not running, settled or needs-you")),
        };
        let lead_view = self.active.clone().ok_or("no open session to lead")?;
        let lead = lead_view.read(cx).rt(cx).session_id.clone();
        let project = self.session_list.read(cx).sessions.iter().find(|row| row.id == lead).and_then(|row| row.project.clone());
        let workspace = self.current_project(cx).map(|p| p.root.to_string_lossy().into_owned());
        let now = baaz_core::clock::now_local();
        let workers = [("fixture-worker-write", "Write 15 questions"), ("fixture-worker-review", "Review them"), ("fixture-worker-import", "Import the approved ones")];
        for (id, label) in workers {
            if !self.session_list.read(cx).sessions.iter().any(|row| row.id == id) {
                let row = crate::sidebar::local_started_row(id, label.to_owned(), project.clone(), workspace.clone(), now);
                self.session_list.update(cx, |list, _| list.sessions.push(row));
            }
            self.session_list.update(cx, |list, cx| list.set_worker_lead(id, &lead, cx));
        }
        self.invalidate_list(cx);
        let at = baaz_core::clock::now_ms() as i64;
        let task = |id: &str, title: &str, provider: &str, role: Role, status: Status, minutes: i64, verdict: Option<Value>| {
            let mut t = baaz_core::tasks::Task {
                id: format!("task-{id}"),
                lead_session: lead.clone(),
                lead_provider: String::new(),
                worker_session: Some(id.to_owned()),
                provider: provider.to_owned(),
                model: None,
                parent: None,
                depth: 1,
                role,
                worktree: None,
                status,
                title: title.to_owned(),
                prompt: String::new(),
                inputs: Vec::new(),
                criteria: Vec::new(),
                check: None,
                scope: Vec::new(),
                verdict,
                report: None,
                budget: Budget::default(),
                used_tokens: 0,
                generation: 0,
                after: Vec::new(),
                watched: false,
                past_workers: Vec::new(),
                base: None,
                fixups: 0,
                stall: None,
                prodded: None,
                effort: None,
                created_at: at,
                updated_at: at,
                started_at: (status != Status::Waiting).then_some(at - minutes * 60_000),
            };
            t.updated_at = at;
            t
        };
        let line = |c: &str, state: &str, by: &str| json!({"criterion": c, "state": state, "by": by});
        let tasks = if settled {
            vec![
                task("fixture-worker-write", "Write 15 questions", "claude-code", Role::Writer, Status::Passed, 6, Some(json!({"criteria": [line("15 questions on fractions", "not proven", "nothing checks it"), line("The tests pass", "met", "the check")]}))),
                task("fixture-worker-review", "Review them", "codex", Role::Reviewer, Status::Passed, 3, Some(json!({"criteria": [line("Each question reviewed as correct", "met", "the reviewer")]}))),
                task("fixture-worker-import", "Import the approved ones", "muse", Role::Writer, Status::Passed, 1, Some(json!({"criteria": [line("14 rows in the questions table", "met", "the check"), line("The wording suits Quiz", "for you to judge", "you")]}))),
            ]
        } else {
            let review = if asking { Status::Running } else { Status::NeedsYou };
            vec![
                task("fixture-worker-write", "Write 15 questions", "claude-code", Role::Writer, Status::Passed, 6, None),
                task("fixture-worker-review", "Review them", "codex", Role::Reviewer, review, 3, None),
                task("fixture-worker-import", "Import the approved ones", "muse", Role::Writer, Status::Waiting, 0, None),
            ]
        };
        // The three are one chain (write → review → import): settled, it
        // folds to one row (docs/90 5.5, D32).
        let mut tasks = tasks;
        for i in 1..tasks.len() {
            let prev = tasks[i - 1].id.clone();
            tasks[i].after = vec![prev];
        }
        let waiting: HashMap<String, String> =
            if asking { HashMap::from([("fixture-worker-review".to_owned(), "Use baaz/session_search?".to_owned())]) } else { HashMap::new() };
        let (rows, summary) = workers_view(&tasks, at, &waiting, &HashMap::new());
        let runtime = lead_view.read(cx).runtime().clone();
        runtime.update(cx, |rt, cx| {
            rt.set_workers(rows, summary, cx);
            rt.workers_open = Some(true);
        });
        Ok(())
    }

    /// `workers-pane`: a stand-in worker opened beside the open session, as
    /// the Workers block's ↗ opens one (docs/85 14.9 capture). Its lane is
    /// the window's scripted stand-in: nothing is sent anywhere.
    #[cfg(feature = "probe")]
    pub(crate) fn step_workers_pane(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if !crate::runtime::captures() {
            return Err("workers-pane opens a stand-in worker: captures only".into());
        }
        let workspace = self.current_project(cx).map(|p| p.root.to_string_lossy().into_owned()).ok_or("no project")?;
        self.open_worker(crate::providers::ProviderId::Codex, None, aui_protocol::PermissionMode::DenyUnmatched, None, workspace, |this, opened, cx| match opened {
            Ok(id) => {
                if let Some(runtime) = this.registry.find_runtime(this.active.as_ref(), &id, cx) {
                    runtime.update(cx, |rt, cx| rt.send_or_queue("Review the 15 questions in questions.md against the three criteria.".into(), cx));
                }
                // As a real worker: its lead's block names it.
                if let Some(lead) = this.active.clone() {
                    let runtime = lead.read(cx).runtime().clone();
                    runtime.update(cx, |rt, _| {
                        if let Some(row) = rt.workers.iter_mut().find(|row| row.title.as_ref() == "Review them") {
                            row.id = id.clone().into();
                        }
                    });
                }
                this.session_list.update(cx, |list, _| {
                    if !list.sessions.iter().any(|row| row.id == id) {
                        list.sessions.push(crate::sidebar::local_started_row(&id, "Review them".into(), None, None, baaz_core::clock::now_local()));
                    }
                });
                this.open_worker_beside(&id, cx);
            }
            Err(why) => crate::baaz_log!("workers-pane: the stand-in did not open ({why})"),
        }, window, cx);
        Ok(())
    }
}

#[cfg(test)]
mod needs_you_tests {
    use super::*;

    /// docs/90 6.7 (F-136): a brief file is read from the session's folder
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
            model: None,
            parent: None,
            depth: 1,
            role: Role::Writer,
            worktree: None,
            status: Status::Running,
            title: "Build packs".into(),
            prompt: String::new(),
            inputs: Vec::new(),
            criteria: Vec::new(),
            check: None,
            scope: Vec::new(),
            verdict: None,
            report: None,
            budget: Budget::default(),
            used_tokens: 0,
            generation: 0,
            after: Vec::new(),
            watched: false,
            past_workers: Vec::new(),
            base: None,
            fixups: 0,
            stall: None,
            prodded: None,
            effort: None,
            created_at: 0,
            updated_at: 0,
            started_at: Some(0),
        }
    }

    /// docs/90 5.7 (F-070): an effort is checked against the provider's own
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

    /// docs/90 1.6 (F-073, F-086): a running worker waiting on an approval
    /// reads Needs you on its lead's row, with what it waits for; one not
    /// waiting reads Running; a settled task never reads Needs you from a
    /// leftover wait.
    #[test]
    fn a_worker_waiting_on_an_approval_reads_needs_you_on_its_lead() {
        let tasks = vec![running("w-1"), running("w-2")];
        let waiting = HashMap::from([("w-1".to_owned(), "Use baaz/session_search?".to_owned())]);
        let (rows, _) = workers_view(&tasks, 5 * 60_000, &waiting, &HashMap::new());
        assert_eq!(rows[0].state, aui::transcript::WorkerState::NeedsYou);
        assert_eq!(rows[0].elapsed.as_ref(), "Use baaz/session_search? · 5m");
        assert_eq!(rows[1].state, aui::transcript::WorkerState::Running);
        let mut passed = running("w-1");
        passed.status = Status::Passed;
        let (rows, _) = workers_view(&[passed], 0, &waiting, &HashMap::new());
        assert_eq!(rows[0].state, aui::transcript::WorkerState::Passed, "only a running task asks");
    }

    /// docs/90 5.5 (rule 36, F-055, F-084): on a frozen clock, a running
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
        assert_eq!((rows[0].state, rows[0].elapsed.as_ref()), (WorkerState::Running, "idle · 4m"));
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

    /// docs/90 5.13 (F-130): the lead stopped a queued reviewer before it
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

/// [`judge`] with the check the task names, else the one its folder has.
#[cfg(test)]
fn judge_found(task: Task, lead: Option<&std::path::Path>) -> (Task, Option<String>) {
    let found = task.check.clone().map(baaz_core::checks::Check::Command);
    let check = found.unwrap_or_else(|| baaz_core::checks::detect(std::path::Path::new(&task.worktree.clone().unwrap_or_default())));
    judge(task, lead, Ok(check))
}

#[cfg(test)]
mod writer_base_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn overlap_reply_names_the_catalog_landing_tool() {
        let paths = ["changed.txt".to_owned()];
        let reply = land_overlap("task-1", &paths);
        assert_eq!(reply["choices"][0]["then"], format!("{} again with the same tasks", names::TASK_LAND));
        assert_eq!(reply["choices"][1]["then"], json!({
            "tool": names::TASK_LAND, "tasks": ["task-1"], "skip_paths": paths,
        }));
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").current_dir(dir).args(args).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// docs/90 5.1 (F-071): a writer is cut from its dirty lead's snapshot;
    /// `task.base` is that snapshot (what the done-check and `task_land`
    /// measure from), and the delegate answer lists what was carried and
    /// what was left out.
    #[test]
    fn a_writers_base_is_the_snapshot_of_its_dirty_lead() {
        let dir = std::env::temp_dir().join(format!("baaz-writer-base-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lead")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let (root, state) = (dir.join("lead"), dir.join("state"));
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.email", "t@example.invalid"]);
        git(&root, &["config", "user.name", "T"]);
        std::fs::write(root.join(".gitignore"), "dist/\n").unwrap();
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", "first"]);
        let head = git(&root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("plan.md"), "the approved plan\n").unwrap();
        std::fs::create_dir_all(root.join("dist")).unwrap();
        std::fs::write(root.join("dist/out.js"), "built\n").unwrap();

        let mut task = queued_writer();
        let (worktree, carried) = cut_writer_worktree(&mut task, &state, &root, None, "baaz/").expect("cut");
        let base = task.base.clone().expect("a base");
        assert_ne!(base, head, "the base is a snapshot, not HEAD");
        assert_eq!(git(&root, &["rev-parse", &format!("{base}^")]), head);
        assert_eq!(worktree.base, base);
        assert_eq!(task.worktree.as_deref(), Some(worktree.path.to_string_lossy().as_ref()));
        assert_eq!(std::fs::read_to_string(worktree.path.join("plan.md")).unwrap(), "the approved plan\n", "the worker sees the approved plan");
        assert_eq!(carried["carried"], json!(["plan.md"]));
        assert_eq!(carried["skipped"], json!([{"path": "dist/", "why": "ignored"}]));
        assert_eq!(carried["from"], json!(head));
        baaz_core::db::close(baaz_core::db::path_in(&state));
        let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", &worktree.path.to_string_lossy()]).output();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 5.6 (F-086): a stopped task with nothing committed lets go
    /// of its worktree at once; one with commits keeps it until its lead is
    /// archived; afterwards `git worktree list` shows only main.
    #[test]
    fn a_stopped_tasks_worktree_goes_unless_it_holds_commits() {
        let dir = std::env::temp_dir().join(format!("baaz-task-release-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lead")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let (root, state) = (dir.join("lead"), dir.join("state"));
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", "first"]);
        let worktrees = || git(&root, &["worktree", "list", "--porcelain"]).lines().filter(|l| l.starts_with("worktree ")).count();

        let mut idle = Task { id: "task-idle0000".into(), ..queued_writer() };
        let (made, _) = cut_writer_worktree(&mut idle, &state, &root, None, "baaz/").expect("cut");
        idle.status = Status::Stopped;
        release_task_worktree(&state, &idle);
        assert!(!made.path.exists(), "nothing committed: removed at once");

        let mut worked = Task { id: "task-work0000".into(), ..queued_writer() };
        let (made, _) = cut_writer_worktree(&mut worked, &state, &root, None, "baaz/").expect("cut");
        std::fs::write(made.path.join("b.txt"), "work\n").unwrap();
        git(&made.path, &["add", "-A"]);
        git(&made.path, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", "work"]);
        worked.status = Status::Stopped;
        release_task_worktree(&state, &worked);
        assert!(made.path.exists(), "commits: kept");
        assert_eq!(worktrees(), 2);
        archive_lead_task_worktrees(&state, &[worked]);
        assert!(!made.path.exists(), "the lead's archive removes it");
        assert_eq!(worktrees(), 1, "only main afterwards");
        assert!(!git(&root, &["branch", "--list", &made.branch]).is_empty(), "its branch is kept");
        baaz_core::db::close(baaz_core::db::path_in(&state));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A lead repo whose git-ignored `node_modules` holds the tool its
    /// check calls (`faketest`), and a state dir beside it.
    fn lead_with_dependencies(tag: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("baaz-deps-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lead/node_modules/.bin")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let (root, state) = (dir.join("lead"), dir.join("state"));
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "node_modules/\ntarget/\n").unwrap();
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", "first"]);
        let tool = root.join("node_modules/.bin/faketest");
        std::fs::write(&tool, "#!/bin/sh\necho 'tests pass'\n").unwrap();
        std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        (dir, root, state)
    }

    fn worked(task: &mut Task, folder: &Path) {
        std::fs::write(folder.join("b.txt"), "work\n").unwrap();
        git(folder, &["add", "-A"]);
        git(folder, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", "work"]);
        task.status = Status::Reported;
        task.worker_session = Some("w".into());
        task.report = Some(json!({"result": "done"}));
    }

    /// docs/90 5.10 (F-124), 5.11 (F-128): a writer's worktree gets a
    /// clone of its own of the lead's installed dependencies at the cut
    /// (and again at the check, when they went), so Baaz's check finds the
    /// tool and the worker's writes there never reach the lead's folder;
    /// never the build output.
    #[test]
    fn a_writers_check_runs_with_the_leads_dependencies() {
        let (dir, root, state) = lead_with_dependencies("found");
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        let mut task = queued_writer();
        let (worktree, carried) = cut_writer_worktree(&mut task, &state, &root, None, "baaz/").expect("cut");
        assert_eq!(carried["dependencies"]["cloned_from_this_folder"], json!(["node_modules"]), "the answer says what was cloned");
        assert!(carried["dependencies"].get("linked_from_this_folder").is_none(), "nothing linked on APFS: {carried}");
        assert!(worktree.path.join("node_modules/.bin/faketest").exists(), "cloned at the cut");
        assert!(!worktree.path.join("node_modules/.bin").symlink_metadata().unwrap().file_type().is_symlink(), "the worker's own, not a link");
        std::fs::write(worktree.path.join("node_modules/.bin/scratch"), "x").unwrap();
        assert!(!root.join("node_modules/.bin/scratch").exists(), "a write in the clone never reaches the lead");
        assert!(!worktree.path.join("target").exists(), "build output is never lent");
        // The worker removed them: the check clones them again.
        std::fs::remove_dir_all(worktree.path.join("node_modules")).unwrap();
        worked(&mut task, &worktree.path);
        task.check = Some("PATH=node_modules/.bin:$PATH faketest".into());
        let (judged, fixup) = judge_found(task, Some(&root));
        assert_eq!(judged.status, Status::Passed, "{:?}", judged.verdict);
        assert_eq!(fixup, None);
        assert_eq!(git(&worktree.path, &["status", "--porcelain"]), "", "the cloned folder leaves the worktree clean");
        assert!(worktree.path.join("node_modules/.bin/faketest").exists(), "cloned again at the check");
        baaz_core::db::close(baaz_core::db::path_in(&state));
        let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", &worktree.path.to_string_lossy()]).output();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 5.10 (F-124): a check that cannot run where the worker's
    /// change is (a tool nobody installed) is Baaz's: the worker is never
    /// told to fix it (no fix-up message, its one fix-up kept), the task
    /// needs the person, and the lead hears it is not the worker's.
    #[test]
    fn a_missing_tool_is_baazs_and_never_the_workers_to_fix() {
        let (dir, root, state) = lead_with_dependencies("missing");
        let mut task = queued_writer();
        let (worktree, _) = cut_writer_worktree(&mut task, &state, &root, None, "baaz/").expect("cut");
        worked(&mut task, &worktree.path);
        task.check = Some("no-such-tool-baaz-test run".into());
        let (judged, fixup) = judge_found(task, Some(&root));
        assert_eq!(fixup, None, "nothing goes to the worker");
        assert_eq!(judged.fixups, 0, "its one fix-up turn is still its own");
        assert_eq!(judged.status, Status::NeedsYou);
        let verdict = judged.verdict.clone().unwrap();
        assert_eq!(verdict["failures"], json!([]), "no failure is the worker's: {verdict}");
        assert!(verdict["environment"].as_str().is_some_and(|e| e.contains("not found") && e.contains("Baaz's")), "{verdict}");
        let wake = wake_text(&[judged]);
        assert!(wake.contains("not checked: Baaz could not run"), "{wake}");
        // A real failing test is still the worker's to fix.
        let mut task = queued_writer();
        task.id = "task-failing00".into();
        let (other, _) = cut_writer_worktree(&mut task, &state, &root, None, "baaz/").expect("cut");
        worked(&mut task, &other.path);
        task.fixups = 0;
        task.check = Some("echo 'FAIL adds'; exit 1".into());
        let (judged, fixup) = judge_found(task, Some(&root));
        assert!(fixup.is_some_and(|text| text.contains("Fix it")), "a failing test goes back to the worker");
        assert_eq!(judged.status, Status::Running);
        baaz_core::db::close(baaz_core::db::path_in(&state));
        for wt in [&worktree.path, &other.path] {
            let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", &wt.to_string_lossy()]).output();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 5.10 (F-086): launch sweeps the task worktrees earlier runs
    /// left locked — one whose task is gone (removed, or archived with its
    /// commits: branch kept), one whose task stopped with nothing committed
    /// — and leaves a running task's alone; `git worktree list` shows only
    /// main and the running one afterwards.
    #[test]
    fn launch_sweeps_task_worktrees_left_behind() {
        let (dir, root, state) = lead_with_dependencies("sweep");
        let listed = || git(&root, &["worktree", "list", "--porcelain"]).lines().filter(|l| l.starts_with("worktree ")).count();
        let cut = |id: &str| {
            let mut task = Task { id: id.into(), ..queued_writer() };
            let (made, _) = cut_writer_worktree(&mut task, &state, &root, None, "baaz/").expect("cut");
            (task, made)
        };
        let (_, orphan) = cut("task-orphan000");
        let (_, orphan_work) = cut("task-orphanwk0");
        worked(&mut queued_writer(), &orphan_work.path);
        let (mut stopped, stopped_tree) = cut("task-stopped00");
        stopped.status = Status::Stopped;
        let (mut running, running_tree) = cut("task-running00");
        running.status = Status::Running;
        assert_eq!(listed(), 5);
        let locked = |path: &Path| git(&root, &["worktree", "list", "--porcelain"]).split("\n\n").any(|b| b.contains(&format!("worktree {}", path.display())) && b.contains("locked"));
        assert!(locked(&orphan.path) && locked(&stopped_tree.path), "left locked");

        let gone = sweep_task_worktrees(&state, &[stopped, running], &Default::default());
        assert_eq!(gone, 3, "the two orphans and the stopped task's");
        for path in [&orphan, &orphan_work, &stopped_tree] {
            assert!(!path.path.exists(), "{} swept", path.path.display());
        }
        assert!(running_tree.path.exists(), "a running task's worktree stays");
        assert_eq!(listed(), 2, "main and the running task's");
        assert!(!git(&root, &["branch", "--list", &orphan_work.branch]).is_empty(), "an orphan's commits stay on its branch");
        baaz_core::db::close(baaz_core::db::path_in(&state));
        let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", &running_tree.path.to_string_lossy()]).output();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn queued_writer() -> Task {
        Task {
            id: "task-0123456789".into(),
            lead_session: "lead".into(),
            lead_provider: "claude-code".into(),
            worker_session: None,
            provider: "codex".into(),
            model: None,
            parent: None,
            depth: 1,
            role: Role::Writer,
            worktree: None,
            status: Status::Queued,
            title: "Build packs".into(),
            prompt: String::new(),
            inputs: Vec::new(),
            criteria: Vec::new(),
            check: None,
            scope: Vec::new(),
            verdict: None,
            report: None,
            budget: Budget::default(),
            used_tokens: 0,
            generation: 0,
            after: Vec::new(),
            watched: false,
            past_workers: Vec::new(),
            base: None,
            fixups: 0,
            stall: None,
            prodded: None,
            effort: None,
            created_at: 0,
            updated_at: 0,
            started_at: None,
        }
    }
}

#[cfg(test)]
mod judge_scope_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").current_dir(dir).args(args).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn commit(dir: &Path, message: &str) {
        git(dir, &["add", "-A"]);
        git(dir, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", message]);
    }

    /// A lead repository with `src/app.js` committed, and a worker worktree
    /// cut at `base`.
    fn lead(tag: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("baaz-judge-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lead/src")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let root = dir.join("lead");
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("src/app.js"), "one\n").unwrap();
        commit(&root, "first");
        (dir, root)
    }

    fn worker(dir: &Path, root: &Path, base: &str) -> PathBuf {
        let wt = dir.join("wt");
        git(root, &["worktree", "add", "-q", "-b", "baaz/task-t", &wt.to_string_lossy(), base]);
        wt
    }

    fn task(wt: &Path, base: &str) -> Task {
        Task {
            id: "task-t".into(),
            lead_session: "lead".into(),
            lead_provider: "claude-code".into(),
            worker_session: Some("w".into()),
            provider: "codex".into(),
            model: None,
            parent: None,
            depth: 1,
            role: Role::Writer,
            worktree: Some(wt.to_string_lossy().into_owned()),
            status: Status::Reported,
            title: "Build packs".into(),
            prompt: String::new(),
            inputs: Vec::new(),
            criteria: Vec::new(),
            check: Some("true".into()),
            scope: vec!["src/".into()],
            verdict: None,
            report: Some(json!({"result": "done"})),
            budget: Budget::default(),
            used_tokens: 0,
            generation: 0,
            after: Vec::new(),
            watched: false,
            past_workers: Vec::new(),
            base: Some(base.to_owned()),
            fixups: 1,
            stall: None,
            prodded: None,
            effort: None,
            created_at: 0,
            updated_at: 0,
            started_at: Some(0),
        }
    }

    fn failures(task: &Task) -> Vec<String> {
        serde_json::from_value(task.verdict.as_ref().unwrap()["failures"].clone()).unwrap()
    }

    /// docs/90 5.2 (F-080): the done-check judges only what the worker
    /// changed. A carried baseline (in the snapshot it started from, or
    /// committed by the worker itself while the lead still holds it
    /// uncommitted) passes; a real out-of-scope edit fails, named; a
    /// baseline the lead committed after the cut passes, whether the worker
    /// took the lead's branch in or not.
    #[test]
    fn the_done_check_judges_only_what_the_worker_changed() {
        // Carried in the snapshot (5.1): the plan is in the base.
        let (dir, root) = lead("snapshot");
        std::fs::write(root.join("plan.md"), "the plan\n").unwrap();
        let snap = baaz_core::worktrees::lead_state(&root).unwrap().commit;
        let wt = worker(&dir, &root, &snap);
        std::fs::write(wt.join("src/app.js"), "two\n").unwrap();
        commit(&wt, "work");
        let (judged, _) = judge_found(task(&wt, &snap), Some(&root));
        assert_eq!(judged.status, Status::Passed, "{:?}", judged.verdict);
        // An out-of-scope edit fails, named.
        std::fs::write(wt.join("README.md"), "mine\n").unwrap();
        commit(&wt, "out of scope");
        let (judged, _) = judge_found(task(&wt, &snap), Some(&root));
        assert_eq!(judged.status, Status::NeedsYou);
        assert_eq!(failures(&judged), vec!["files outside the task's scope changed: README.md".to_owned()]);
        let _ = std::fs::remove_dir_all(&dir);

        // Cut at HEAD (before 5.1): the worker commits the lead's
        // uncommitted baseline itself; it equals the lead's file, so it
        // never counts.
        let (dir, root) = lead("carried");
        let head = git(&root, &["rev-parse", "HEAD"]);
        let wt = worker(&dir, &root, &head);
        std::fs::write(root.join("plan.md"), "the plan\n").unwrap();
        std::fs::write(wt.join("plan.md"), "the plan\n").unwrap();
        std::fs::write(wt.join("src/app.js"), "two\n").unwrap();
        commit(&wt, "baseline and work");
        let (judged, _) = judge_found(task(&wt, &head), Some(&root));
        assert_eq!(judged.status, Status::Passed, "{:?}", judged.verdict);

        // The lead commits the same baseline after the cut: still a pass,
        // and also once the worker merges the lead's branch in.
        git(&root, &["add", "plan.md"]);
        std::fs::write(root.join("notes.md"), "lead's own\n").unwrap();
        commit(&root, "lead commits the baseline");
        let (judged, _) = judge_found(task(&wt, &head), Some(&root));
        assert_eq!(judged.status, Status::Passed, "{:?}", judged.verdict);
        git(&wt, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "merge", "-q", "--no-edit", "main"]);
        let (judged, _) = judge_found(task(&wt, &head), Some(&root));
        assert_eq!(judged.status, Status::Passed, "the lead's own notes.md came with the merge: {:?}", judged.verdict);
        // The lead moves on again: what came in with the merge is measured
        // from the merge-base, so it still never counts.
        std::fs::write(root.join("notes.md"), "lead's own, later\n").unwrap();
        commit(&root, "lead moves on");
        let (judged, _) = judge_found(task(&wt, &head), Some(&root));
        assert_eq!(judged.status, Status::Passed, "{:?}", judged.verdict);
        // Without the lead's folder the old measure stands: it fails.
        let (judged, _) = judge_found(task(&wt, &head), None);
        assert_eq!(judged.status, Status::NeedsYou);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
