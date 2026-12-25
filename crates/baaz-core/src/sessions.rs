//! What Baaz knows about a session that the providers have no room for
//! (spec §3.7).
//!
//! * **A name.** No provider lets a client name a session, so `/name`
//!   writes here.
//! * **Hidden, pinned, archived.** Decisions about *this* window's list,
//!   kept here and never sent to a provider.
//! * **Every title** ([`SessionMeta::title`]): the name, the hand-off chain's
//!   title, the generated title, the provider's own title, the first prompt
//!   and the title derived from the transcript, one row's columns.
//! * **The byline, the last error, the right pane's state**: regenerable,
//!   kept so a restart shows what the window showed.
//!
//! Each session's facts are its `session` row in `baaz.db` ([`crate::db`]);
//! the window holds them as [`Overrides`], keyed by session id, and writes a
//! snapshot back ([`save`]): only the rows that changed are written, off the
//! UI thread, in one transaction.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::layout::RightKind;

/// The right pane as one session left it: whether it stood open, on which
/// kind, and the Files sub-state (open preview, selection, expansion) for
/// that session. A session with no stored state shows the pane closed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RightState {
    /// Whether the pane stood open. Closed by default: the pane is asked
    /// for, never assumed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
    /// Which kind the pane showed. Files when nothing was ever stored, or
    /// when a newer build stored a kind this one does not know: only this
    /// field falls back, never the entry or the file.
    #[serde(default, deserialize_with = "crate::store::lenient")]
    pub kind: RightKind,
    /// The tree id of the open Files preview, if one stood open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_preview: Option<String>,
    /// The last selected file id, kept when the preview closes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_selected: Option<String>,
    /// The directory ids standing open in the Files tree.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files_expanded: Vec<String>,
    /// The kind stacked below the top one, if a lower pane
    /// stood open. Absent from every record written before it, and from
    /// any with no lower pane; a kind this build does not know reads as
    /// none.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::store::lenient")]
    pub lower: Option<RightKind>,
    /// The top pane's share of the pane's height, if the divider was ever
    /// dragged (`crate::layout::clamp_split` holds it on read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<f32>,
}

/// The share is clamped into a finite range wherever it is set, so the
/// record's equality is an equivalence ([`SessionMeta`] is compared whole
/// to tell which rows changed).
impl Eq for RightState {}

/// Baaz's own facts about one session.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    /// The name `/name` or the row's pencil gave it. `None` means "whatever
    /// the index calls it"; it is cleared rather than set to an empty string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Hidden from this window's list. A hidden session is never loaded.
    /// Written by Baaz for its side sessions and browser chats and by
    /// "Clear empty sessions"; an older build also wrote it for `/hide`,
    /// and such a session (one with turns) now reads as archived
    /// (Hide folded into Archive).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// The title derived from the transcript — the first user prompt, or the
    /// first `userShell` command when the session has no user text at all —
    /// cached so the `session/read` that found the shell form happens once
    /// (finding F10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_title: Option<String>,
    /// The automatically generated title for this session:
    /// 3–6 words harvested off a throwaway side session's `turn/completed`.
    /// Ranked directly under [`Self::name`] in the label order, and never
    /// written to the server — `session/rename` stays untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_title: Option<String>,
    /// A title generation already ran (or is running) for this session. The
    /// once-ever marker: set the moment a generation starts, persisted, so
    /// resume, reconnect, replay and restart never earn a second one, and a
    /// retry budget of one is enforced per session, not per run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_attempted: bool,
    /// One of this app's throwaway title/summary side sessions. The explicit
    /// record behind the hide rule: written (with `hidden`) the moment the
    /// side id is minted — before `session/start` runs — so a crash between
    /// the start and the hide still hides by record after a restart, and a
    /// restart mid-flight still hides, counts, indexes and titles nothing.
    /// muse 1.3.0 rejects any `session/start` id that is not its own id
    /// shape, so the id carries no namespace to match on; this flag is the
    /// only recognition.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub side_session: bool,
    /// A browser chat: a session of kind `browser` in the
    /// hidden browser workspace, reached from the line, the card and its
    /// task folder, never from the Sessions sidebar.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub browser_chat: bool,
    /// Pinned to the top of the sidebar's date view, in its own group.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Archived out of the sidebar's list (shown only from the Sessions menu).
    /// An archived session stays on disk and is never loaded while archived.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// The first line of the last assistant text block, written when a turn
    /// completes in this app. Free — the fold is already in memory — and the
    /// sidebar's description line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary: Option<String>,
    /// The user's last request in this session, excerpted the free way and
    /// written beside [`Self::last_summary`] on every completed turn. The
    /// byline's ask half: together they are the row's two lines, free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ask: Option<String>,
    /// The last turn's terminal error message, written on `turn/completed`
    /// with terminal `"failed"` and cleared by the next turn's start or its
    /// success. What a closed session's `Failed` row stands on — the wire
    /// carries no per-session error, so Baaz remembers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// A turn finished while nobody read it to the end (task 3.1): what a
    /// row's `DoneUnread` stands on across restarts. In the cache half: it
    /// is rewritten on finished turns, and losing it reads as "nothing
    /// unread", which is harmless.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
    /// The project this session was started in: the adoption it groups
    /// under even when its folder is a worktree of the project's root.
    /// Written at `session/start`; always serialized, so a file that says
    /// nothing about a session says `"project":null` rather than staying
    /// silent about the question.
    #[serde(default)]
    pub project: Option<String>,
    /// The handoff that retired this session: the fresh destination
    /// session id, written on activation. The destination's row carries
    /// the other half, so both survive restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_to: Option<String>,
    /// The handoff this session was born from: the source session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_from: Option<String>,
    /// The source session's wire provider id: what the sidebar row's
    /// "from `<Provider>`" byline reads without joining another record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_from_provider: Option<String>,
    /// The chain's title, written on the destination at activation from the
    /// source's current display title (`docs/22-handoff.md` §8). Ranked
    /// directly under a user rename of the head, above the session's own
    /// title, so the chain keeps one title across providers and restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_title: Option<String>,
    /// The right pane as this session left it (Z2): open, kind, and the
    /// Files preview/selection/expansion. `None` shows the pane closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<RightState>,
    /// The provider's own display title from the `OpenSession` /
    /// `ResumeSession` ack, or a listed row's title, when it supplied one:
    /// the ladder's rung under the generated title, above the first prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_title: Option<String>,
    /// The first prompt this app sent (or an import read): the ladder's rung
    /// under the provider's title, so a rejoin never blanks a row back to
    /// [`crate::sidebar::UNNAMED`] before the auto-title lands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    /// What the session's composer held, unsent, when Baaz quit: the
    /// app's own JSON. Taken out when the session opens again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    /// The approval mode the session last stood in, and plan mode over it
    /// ([`crate::projects::standing_name`]): what it reopens in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The effort it last stood on ([`crate::projects::effort_string`]);
    /// `None` is the provider's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl SessionMeta {
    /// The session's title from its own row, by the one precedence
    /// ([`crate::titles::shown_title`]). `None`: nothing to call it by.
    pub fn title(&self) -> Option<&str> {
        crate::titles::shown_title(&crate::titles::TitleSources::of(self)).map(|(_, title)| title)
    }
}

/// Every override this window knows, keyed by session id.
pub type Overrides = HashMap<String, SessionMeta>;

/// Whether this run's database holds any session facts.
pub fn stored() -> bool {
    crate::db::read(crate::db::path(), |db| {
        db.conn
            .query_row("SELECT EXISTS(SELECT 1 FROM session WHERE has_meta = 1)", [], |row| row.get::<_, bool>(0))
            .unwrap_or(false)
    })
    .unwrap_or(false)
}

/// Read every session's facts from the database. Blocking: it waits for
/// the writer, behind every write queued before it.
pub fn read() -> Overrides {
    take_soon();
    crate::db::read(crate::db::path(), |db| {
        crate::db::sessions::load_front(&db.conn, &mut db.front).map(|(meta, _)| meta)
    })
    .and_then(|loaded| {
        loaded.map_err(|error| crate::baaz_log!("db: sessions do not read ({error})")).ok()
    })
    .unwrap_or_default()
}

/// What a window builds its sidebar from (docs/87 18.8): the facts and the
/// provider records together, from one read of the `session` table — both
/// live on its rows, and a boot used to run the same query twice for them.
/// The records follow [`crate::provider_sessions::read`]'s capture rule.
/// Blocking: it waits for the writer, behind every write queued before it.
pub fn read_front() -> (Overrides, crate::provider_sessions::ProviderSessionStore) {
    take_soon();
    let (meta, records) = crate::db::read(crate::db::path(), |db| crate::db::sessions::load_front(&db.conn, &mut db.front))
        .and_then(|loaded| loaded.map_err(|error| crate::baaz_log!("db: sessions do not read ({error})")).ok())
        .unwrap_or_default();
    let records = if crate::provider_sessions::readable() { records } else { Default::default() };
    (meta, records)
}

/// Write the facts now: [`save`], then wait for it. Blocking (on the writer,
/// never on SQLite here): the quit flush and tests.
pub fn write(overrides: &Overrides) {
    save(overrides);
    crate::db::flush();
}

/// Queue the facts for the writer: the snapshot is taken now, so a later
/// edit always wins, and it replaces a [`save_soon`]
/// snapshot still waiting.
pub fn save(overrides: &Overrides) {
    let mut slot = SOON.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    slot.take();
    queue(crate::db::path(), overrides.clone());
}

#[cfg(test)]
thread_local! {
    static CHECK_SUBMISSION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn queue(path: std::path::PathBuf, snapshot: Overrides) {
    #[cfg(test)]
    if CHECK_SUBMISSION.with(std::cell::Cell::get) {
        assert!(SOON.try_lock().is_err(), "the switch can pass the debounce before it submits");
    }
    crate::db::run(path, move |db| {
        if let Err(error) = crate::db::sessions::save_meta(&mut db.conn, &mut db.front, snapshot) {
            crate::baaz_log!("db: session facts not saved ({error})");
            crate::store::report(crate::store::StoreProblem::WriteFailed { name: "baaz.db".into(), error: error.to_string() });
        }
    });
}

/// The snapshot [`save_soon`] holds until its delay ends.
static SOON: std::sync::Mutex<Option<(std::path::PathBuf, Overrides)>> = std::sync::Mutex::new(None);

/// How long [`save_soon`] waits for more changes.
const SOON_DELAY: std::time::Duration = std::time::Duration::from_millis(750);

/// [`save`] after a short delay, coalescing a burst of pane changes into one
/// write; a change already waiting keeps its earlier due time, so a steady
/// stream still lands every delay. Nothing is written synchronously.
pub fn save_soon(overrides: &Overrides) {
    let first = {
        let mut slot = SOON.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let first = slot.is_none();
        *slot = Some((crate::db::path(), overrides.clone()));
        first
    };
    if first {
        let _ = std::thread::Builder::new().name("sessions:soon".into()).spawn(|| {
            std::thread::sleep(SOON_DELAY);
            take_soon();
        });
    }
}

/// Queue the waiting [`save_soon`] snapshot now, if any, without waiting
/// for the writer: a session switch's ordering point (the writer runs jobs
/// in order, so anything read after it sees the snapshot).
pub fn take_soon() {
    // An empty slot promises the previous snapshot has already been submitted.
    let mut slot = SOON.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((path, snapshot)) = slot.take() {
        queue(path, snapshot);
    }
}

/// Land every queued write (quit, window close).
pub fn flush() {
    take_soon();
    crate::db::flush();
}

/// What forgetting a session clears (D-8): the files Baaz kept for it, and
/// the provider transcript Baaz's own home holds, which is only ever
/// offered for the Trash.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Forgotten {
    /// The parent and message whose branch count falls by one.
    pub branch: Option<(String, String)>,
    /// Removed with the record: the session's sent pictures, its hand-off
    /// snapshot, its note, its MCP configs and its search preview.
    pub removed: Vec<std::path::PathBuf>,
    /// The transcript (and its companion folder) in `claude-home` /
    /// `codex-home`. Never removed here: the person is asked, and a yes
    /// moves it to the Trash.
    pub transcript: Vec<std::path::PathBuf>,
}

/// One session [`forget_sessions`] forgets: its provider, its bare id,
/// whether it was imported (its transcript is the person's own), and its
/// folder (where its checkpoint refs are), when known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Leaving {
    pub provider: String,
    pub id: String,
    pub imported: bool,
    pub folder: Option<std::path::PathBuf>,
}

/// The files Baaz keeps for `session_id` only while it may run: its MCP
/// configs (rewritten at every launch; one holds a copy of the person's own
/// servers' secrets) and the preview a search wrote of it (rewritten at
/// every search). They go when the session is archived or hidden, and when
/// it is forgotten. Pure reads.
/// The folder the desktop tools keep `session_id`'s screenshots in, named
/// as the desktop driver names it (a test in the app keeps the two equal).
pub fn desktop_runs_of(state_dir: &std::path::Path, session_id: &str) -> std::path::PathBuf {
    let name: String = session_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    state_dir.join("desktop-runs").join(if name.is_empty() { "session".to_owned() } else { name })
}

fn running_files(state_dir: &std::path::Path, session_id: &str) -> Vec<std::path::PathBuf> {
    let mcp = crate::terminal_relay::claude_config_dir(state_dir);
    let mut files = provider_claude_code::terminal::session_files(&mcp, session_id);
    files.extend(crate::session_tools::preview_path(state_dir, session_id));
    files.retain(|path| path.is_file());
    files
}

fn remove_all(paths: &[std::path::PathBuf]) {
    for path in paths {
        let gone = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
        if let Err(error) = gone {
            crate::baaz_log!("forget: could not remove {}: {error}", path.display());
        }
    }
}

/// `sessions` were archived or hidden: what they keep only while they may
/// run goes (`running_files`, their memory marks). Everything Undo and a
/// reopen need stays: the rows, the transcripts, the sent pictures, the
/// hand-off snapshot, the note and the checkpoint refs. Blocking (a few
/// file removals).
pub fn put_away_sessions(sessions: &[String]) {
    let state_dir = crate::store::support_dir();
    for id in sessions {
        remove_all(&running_files(&state_dir, id));
    }
    crate::memory::forget_marks(&state_dir, sessions);
}

/// What forgetting `provider`'s session `session_id` would clear under
/// `state_dir`. Pure reads. An imported session's transcript lives in the
/// person's own home (docs/72) and is never offered; a Muse session's lives
/// with Muse.
pub fn forget_plan(state_dir: &std::path::Path, provider: &str, session_id: &str, imported: bool) -> Forgotten {
    let mut removed = crate::sent::files_of(state_dir, session_id);
    let snapshot = state_dir.join("handoff").join(format!("{}.json", crate::sent::file_stem(session_id)));
    if snapshot.is_file() {
        removed.push(snapshot);
    }
    removed.extend(provider::note::stored_path(state_dir, session_id).filter(|note| note.is_file()));
    removed.extend(running_files(state_dir, session_id));
    // The desktop tools' screenshots of it, which its transcript points at.
    let desktop = desktop_runs_of(state_dir, session_id);
    if desktop.is_dir() {
        removed.push(desktop);
    }
    let transcript = if imported { Vec::new() } else { transcript_in_home(state_dir, provider, session_id) };
    Forgotten { removed, transcript, branch: None }
}

/// The transcript files Baaz's own home for `provider` holds for
/// `session_id`: real files and folders only (a link out of the home is
/// never followed), and only under that home.
fn transcript_in_home(state_dir: &std::path::Path, provider: &str, session_id: &str) -> Vec<std::path::PathBuf> {
    let safe = !session_id.is_empty() && !session_id.contains(['/', '\\']) && session_id != "." && session_id != "..";
    if !safe {
        return Vec::new();
    }
    let real = |path: &std::path::Path| std::fs::symlink_metadata(path).ok().filter(|meta| !meta.file_type().is_symlink());
    let mut out = Vec::new();
    if provider == crate::import::CLAUDE {
        let projects = provider_claude_code::home::home_dir(state_dir).join("projects");
        let Some(true) = real(&projects).map(|meta| meta.is_dir()) else { return out };
        for slug in std::fs::read_dir(&projects).into_iter().flatten().flatten() {
            if !real(&slug.path()).is_some_and(|meta| meta.is_dir()) {
                continue;
            }
            let file = slug.path().join(format!("{session_id}.jsonl"));
            if real(&file).is_some_and(|meta| meta.is_file()) {
                out.push(file);
            }
            let companion = slug.path().join(session_id);
            if real(&companion).is_some_and(|meta| meta.is_dir()) {
                out.push(companion);
            }
        }
    } else if provider == crate::import::CODEX {
        fn walk(dir: &std::path::Path, suffix: &str, depth: usize, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let Ok(kind) = entry.file_type() else { continue };
                let path = entry.path();
                if kind.is_dir() && depth > 0 {
                    walk(&path, suffix, depth - 1, out);
                } else if kind.is_file() && path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("rollout-") && name.ends_with(suffix)) {
                    out.push(path);
                }
            }
        }
        let sessions = provider_codex::home::home_dir(state_dir).join("sessions");
        if real(&sessions).is_some_and(|meta| meta.is_dir()) {
            walk(&sessions, &format!("-{session_id}.jsonl"), 3, &mut out);
        }
    }
    out.sort();
    out
}

/// Forget `sessions` for good (D-8): everything Baaz keeps on disk for
/// each id goes. In `baaz.db` its row with its turns and attachments, its
/// goal, the branch and opened rows naming it either way, the task rows it
/// led or worked, its import journal rows, and its name on a worktree it
/// made (the worktree and its folder stay: they may hold work). In
/// `transcript.db` its folded turns, stopped turns and search rows. Its
/// checkpoint refs in its folder's repository, when the
/// folder is still there. The captures of the tasks it led. Its sent pictures, hand-off snapshot, note,
/// memory mark, MCP configs and search preview. Returns what was cleared
/// per session, in order; the transcript in each is for the caller to
/// offer for the Trash. Blocking (the file walk, git and the writer): call
/// it off the UI thread.
pub fn forget_sessions(sessions: &[Leaving]) -> Vec<Forgotten> {
    let state_dir = crate::store::support_dir();
    sessions.iter().map(|session| forget_one(&state_dir, session)).collect()
}

fn forget_one(state_dir: &std::path::Path, session: &Leaving) -> Forgotten {
    let (key, id) = (session.provider.clone(), session.id.clone());
    // Its tasks' rows go with it below, and their captures after them.
    let led = crate::db::read(crate::db::path_in(state_dir), move |db| crate::db::tasks::for_lead(&db.conn, &id).unwrap_or_default()).unwrap_or_default();
    let id = session.id.clone();
    let (key, uuids, branch) = crate::db::read(crate::db::path_in(state_dir), move |db| {
        let key = if key.is_empty() { crate::db::sessions::provider_of(&db.conn, &id).ok().flatten().unwrap_or_default() } else { key };
        let branch = db.conn.query_row("SELECT source, message FROM branch WHERE session = ?1", [&id], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        match crate::db::sessions::forget(&mut db.conn, &mut db.front, &key, &id) {
            Ok(uuids) => (key, uuids, branch),
            Err(error) => {
                crate::baaz_log!("db: forgetting a session failed ({error})");
                (key, Vec::new(), None)
            }
        }
    }).unwrap_or_else(|| (session.provider.clone(), Vec::new(), None));
    crate::walks::forget(state_dir, &led);
    match crate::transcripts::with_store(state_dir, |conn| crate::transcripts::forget_everywhere(conn, &key, &session.id)) {
        Ok(Ok(())) => {}
        Ok(Err(error)) | Err(error) => crate::baaz_log!("forget: the transcript store keeps {} ({error})", session.id),
    }
    if let Some(folder) = session.folder.as_deref().filter(|folder| folder.is_dir()) {
        for uuid in &uuids {
            match crate::checkpoints::delete_session_refs(folder, uuid) {
                Ok(0) => {}
                Ok(n) => crate::baaz_log!("forget: {n} checkpoint ref(s) of {uuid} deleted"),
                Err(error) => crate::baaz_log!("forget: the checkpoint refs of {uuid} stay ({error})"),
            }
        }
    }
    let mut plan = forget_plan(state_dir, &key, &session.id, session.imported);
    plan.branch = branch;
    remove_all(&plan.removed);
    crate::memory::forget_marks(state_dir, std::slice::from_ref(&session.id));
    plan
}

/// A provider draft's provisional id `old` became the id its child minted,
/// `new`: everything Baaz keeps on disk under `old` moves to `new`. In
/// `baaz.db` the attachments sent while opening (after what `new` already
/// holds, their picture paths following the folder), the goal, branch,
/// opened, task and import rows, and a worktree's maker; in
/// `transcript.db` its rows. On disk the pictures in `sent/<old>/`, the
/// hand-off snapshot, the note and the memory mark. Its MCP configs and
/// search preview go (rewritten under the id the child runs as). Nothing
/// under `new` is overwritten. The reply carries the file paths moved.
pub fn queue_rekey_session(provider: &str, old: &str, new: &str) -> crate::db::Reply<Vec<(std::path::PathBuf, std::path::PathBuf)>> {
    let state_dir = crate::store::support_dir();
    let (provider, old, new) = (provider.to_owned(), old.to_owned(), new.to_owned());
    crate::db::queued_call_with_optional_db(crate::db::path_in(&state_dir), move |db| {
        rekey_session_in(db, &state_dir, &provider, &old, &new)
    })
}

/// Complete a rename and return the paths moved. Blocking.
pub fn rekey_session(provider: &str, old: &str, new: &str) -> Vec<(std::path::PathBuf, std::path::PathBuf)> {
    if old == new { return Vec::new(); }
    queue_rekey_session(provider, old, new).wait().unwrap_or_default()
}

fn rekey_session_in(
    db: Option<&mut crate::db::Opened>,
    state_dir: &std::path::Path,
    provider: &str,
    old: &str,
    new: &str,
) -> Vec<(std::path::PathBuf, std::path::PathBuf)> {
    if old == new { return Vec::new(); }
    let (old_stem, new_stem) = (crate::sent::file_stem(old), crate::sent::file_stem(new));
    let stored_provider;
    let provider = if provider.is_empty() {
        stored_provider = db.as_ref().and_then(|db| crate::db::sessions::provider_of(&db.conn, old).ok().flatten()).unwrap_or_default();
        &stored_provider
    } else {
        provider
    };
    let pictures = db.map(|db| rekey_session_rows(db, state_dir, provider, old, new, &old_stem, &new_stem)).unwrap_or_default();
    match crate::transcripts::with_store(state_dir, |conn| crate::transcripts::rekey(conn, provider, old, new)) {
        Ok(Ok(())) => {}
        Ok(Err(error)) | Err(error) => crate::baaz_log!("rekey: the transcript store keeps {old} ({error})"),
    }
    let moves = [
        (state_dir.join("handoff").join(format!("{old_stem}.json")), state_dir.join("handoff").join(format!("{new_stem}.json"))),
    ];
    let notes = provider::note::stored_path(state_dir, old).zip(provider::note::stored_path(state_dir, new));
    for (from, to) in moves.into_iter().chain(notes) {
        if !from.is_file() {
            continue;
        }
        if to.exists() {
            let _ = std::fs::remove_file(&from);
        } else if let Err(error) = std::fs::rename(&from, &to) {
            crate::baaz_log!("rekey: {} stays ({error})", from.display());
        }
    }
    if crate::memory::mark(state_dir, new).is_none() {
        crate::memory::copy_mark(state_dir, old, new);
    }
    crate::memory::forget_marks(state_dir, &[old.to_owned()]);
    remove_all(&running_files(state_dir, old));
    pictures
}

/// Keep the original file readable until its row has moved. If the row
/// cannot move, it keeps the original path and the extra link is removed.
fn rekey_session_rows(
    db: &mut crate::db::Opened,
    state_dir: &std::path::Path,
    provider: &str,
    old: &str,
    new: &str,
    old_stem: &str,
    new_stem: &str,
) -> Vec<(std::path::PathBuf, std::path::PathBuf)> {
    // A collision or failed link leaves the original file and its recorded path together.
    let from_dir = state_dir.join("sent").join(old_stem);
    let to_dir = state_dir.join("sent").join(new_stem);
    let mut pictures = Vec::new();
    if old_stem != new_stem && from_dir.is_dir() {
        match std::fs::create_dir_all(&to_dir) {
            Ok(()) => {
                for entry in std::fs::read_dir(&from_dir).into_iter().flatten().flatten() {
                    if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                        continue;
                    }
                    let from = entry.path();
                    let to = to_dir.join(entry.file_name());
                    match std::fs::hard_link(&from, &to) {
                        Ok(()) => pictures.push((from, to)),
                        Err(error) => crate::baaz_log!("rekey: {} stays ({error})", from.display()),
                    }
                }
            }
            Err(error) => crate::baaz_log!("rekey: {} stays ({error})", from_dir.display()),
        }
    }
    if let Err(error) = crate::db::sessions::rekey(&mut db.conn, provider, old, new, &pictures) {
        crate::baaz_log!("db: could not move {old} to {new}: {error}");
        for (_, to) in pictures.drain(..) {
            let _ = std::fs::remove_file(to);
        }
    }
    if !pictures.is_empty() {
        for (from, _) in &pictures {
            let _ = std::fs::remove_file(from);
        }
        if old_stem != new_stem {
            let _ = std::fs::remove_dir(&from_dir);
        }
    }
    pictures
}

/// Every place under `state_dir` that still names `id`: a file or folder
/// whose name holds it, a file whose bytes hold it, and for each SQLite
/// file (read through SQLite, so deleted pages and the WAL never count)
/// every table with a text value holding it. What a forget is tested
/// against.
#[cfg(any(test, feature = "test-support"))]
pub fn holders_of(state_dir: &std::path::Path, id: &str) -> Vec<String> {
    fn walk(dir: &std::path::Path, id: &str, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let shown = path.to_string_lossy().into_owned();
            if entry.file_name().to_string_lossy().contains(id) {
                found.push(format!("name {shown}"));
            }
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                walk(&path, id, found);
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            if bytes.starts_with(b"SQLite format 3\0") {
                let Ok(conn) = rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { continue };
                let tables: Vec<String> = conn
                    .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
                    .and_then(|mut stmt| stmt.query_map([], |row| row.get(0))?.collect())
                    .unwrap_or_default();
                for table in tables {
                    let Ok(mut stmt) = conn.prepare(&format!("SELECT * FROM \"{table}\"")) else { continue };
                    let columns = stmt.column_count();
                    let Ok(mut rows) = stmt.query([]) else { continue };
                    let mut holds = false;
                    while let Ok(Some(row)) = rows.next() {
                        holds |= (0..columns).any(|ix| matches!(row.get_ref(ix), Ok(rusqlite::types::ValueRef::Text(text)) if String::from_utf8_lossy(text).contains(id)));
                    }
                    if holds {
                        found.push(format!("row {shown} {table}"));
                    }
                }
            } else if !shown.ends_with("-wal") && !shown.ends_with("-shm") && bytes.windows(id.len().max(1)).any(|window| window == id.as_bytes()) {
                found.push(format!("bytes {shown}"));
            }
        }
    }
    let mut found = Vec::new();
    if !id.is_empty() {
        walk(state_dir, id, &mut found);
    }
    found.sort();
    found
}

/// A `userShell` command turned into a row's title (finding F10).
///
/// `!` is how the person typed it and `$` is how the transcript draws it;
/// neither belongs in a sidebar row, which has one line and wants the words.
pub fn shell_title(command: &str) -> Option<String> {
    let text = command.trim().trim_start_matches(['!', '$']).trim();
    if text.is_empty() {
        return None;
    }
    Some(text.to_owned())
}

/// The transcript's own first user prompt, as a row's title: a session is
/// named after what the person said, never after a command the agent ran.
///
/// `submissions` are the fold's recorded `command_text`s, oldest first (the
/// map is keyed by time-ordered command id); `turns` are the folded turns in
/// wire order. The earliest recorded submission wins — at `turn/started`
/// the server has not echoed the `userMessage` yet, but `submit` already
/// recorded it — then the earliest folded user turn, which covers replays
/// and restarts that recorded nothing. A submission wearing the `!`/`$`
/// shell marker is a shell invocation, not prose, and is skipped: the
/// shell fallback ([`shell_title`]) names those sessions. First line only,
/// whitespace-collapsed, cut where a sidebar row would truncate it anyway
/// ([`crate::sidebar::one_line`]).
pub fn first_user_title(submissions: &[&str], turns: &[aui_protocol::Turn]) -> Option<String> {
    fn first_line(text: &str) -> Option<&str> {
        // A worker's brief or a message from Baaz is named by its own words,
        // never by its frame (docs/90 5.4).
        let line = crate::origin::words(text).lines().next().map(str::trim).unwrap_or("");
        (!line.is_empty()).then_some(line)
    }
    let said = submissions
        .iter()
        .map(|submission| submission.trim())
        .filter(|submission| !submission.is_empty() && !submission.starts_with(['!', '$']))
        .find_map(first_line)
        .or_else(|| {
            turns.iter().find_map(|turn| match turn {
                aui_protocol::Turn::User { text, .. } => first_line(text),
                _ => None,
            })
        })?;
    let title = crate::sidebar::one_line(said);
    (!title.is_empty()).then_some(title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rekey_moves_independent_stores_when_the_main_database_cannot_open() {
        let state = TempState::new("rekey-main-unavailable");
        let (old, new) = ("before", "after");
        std::fs::create_dir(crate::db::path_in(&state.dir)).unwrap();
        let handoffs = state.dir.join("handoff");
        std::fs::create_dir(&handoffs).unwrap();
        std::fs::write(handoffs.join("before.json"), "handoff").unwrap();
        let old_note = provider::note::stored_path(&state.dir, old).unwrap();
        let new_note = provider::note::stored_path(&state.dir, new).unwrap();
        std::fs::create_dir_all(old_note.parent().unwrap()).unwrap();
        std::fs::write(&old_note, "note").unwrap();
        assert!(crate::memory::set_mark(&state.dir, old, "stamp"));
        crate::transcripts::with_store(&state.dir, |conn| {
            crate::transcripts::write_from(conn, "codex", old, "source", &[], 0).unwrap();
        }).unwrap();

        rekey_session("codex", old, new);

        assert_eq!(std::fs::read_to_string(handoffs.join("after.json")).ok().as_deref(), Some("handoff"));
        assert!(!handoffs.join("before.json").exists());
        assert_eq!(std::fs::read_to_string(new_note).ok().as_deref(), Some("note"));
        assert!(!old_note.exists());
        assert_eq!(crate::memory::mark(&state.dir, new).as_deref(), Some("stamp"));
        assert!(crate::memory::mark(&state.dir, old).is_none());
        crate::transcripts::with_store(&state.dir, |conn| {
            assert!(crate::transcripts::stored(conn, "codex", old).unwrap().is_none());
            assert_eq!(crate::transcripts::stored(conn, "codex", new).unwrap().unwrap().source, "source");
        }).unwrap();
    }

    #[test]
    fn a_failed_picture_move_keeps_the_file_at_its_recorded_path() {
        let _state = TempState::new("picture-conflict");
        let (old, new) = ("picture-before", "picture-after");
        let picture = crate::sent::save_picture(old, "png", b"original").unwrap();
        std::fs::write(crate::sent::folder(new), b"obstructed").unwrap();
        let attachment = aui_protocol::Attachment {
            name: "image.png".into(), kind: aui_protocol::AttachmentKind::Image, size_bytes: Some(8),
            meta: None, state: aui_protocol::UploadState::Ready, path: Some(picture), quote_of: None,
        };
        crate::sent::append("codex", old, crate::sent::SentItem {
            turn_id: "turn".into(), text: "picture".into(), attachments: vec![attachment], ..Default::default()
        });
        rekey_session("codex", old, new);
        let moved = crate::sent::load("codex", new);
        let path = moved[0].attachments[0].path.as_ref().unwrap();
        assert_eq!(std::fs::read(path).ok().as_deref(), Some(b"original".as_slice()));
    }

    /// A temp state dir for one test, the env lock held, restored after.
    struct TempState {
        _guard: std::sync::MutexGuard<'static, ()>,
        old: Option<std::ffi::OsString>,
        dir: std::path::PathBuf,
    }

    impl TempState {
        fn new(tag: &str) -> Self {
            let guard = crate::store::test_env_lock();
            let old = std::env::var_os("BAAZ_STATE_DIR");
            let dir = std::env::temp_dir().join(format!("baaz-sessions-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var("BAAZ_STATE_DIR", &dir);
            Self { _guard: guard, old, dir }
        }
    }

    impl Drop for TempState {
        fn drop(&mut self) {
            crate::db::close(crate::db::path_in(&self.dir));
            match self.old.take() {
                Some(value) => std::env::set_var("BAAZ_STATE_DIR", value),
                None => std::env::remove_var("BAAZ_STATE_DIR"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Every fact, the person's and the regenerable, round-trips through
    /// the session's row; an edit writes only that row, and an entry that
    /// leaves the snapshot leaves the table.
    #[test]
    fn facts_round_trip_through_the_session_rows() {
        let state = TempState::new("roundtrip");
        let mut overrides = Overrides::new();
        overrides.insert(
            "a".into(),
            SessionMeta {
                name: Some("Kept".into()),
                pinned: true,
                last_summary: Some("did a thing".into()),
                provider_title: Some("Provider title".into()),
                first_prompt: Some("first".into()),
                right: Some(RightState { open: true, kind: crate::layout::RightKind::Changes, ..RightState::default() }),
                ..SessionMeta::default()
            },
        );
        overrides.insert("b".into(), SessionMeta { archived: true, ..SessionMeta::default() });
        write(&overrides);
        assert!(stored());
        assert_eq!(read(), overrides);
        overrides.remove("b");
        overrides.get_mut("a").unwrap().name = Some("Renamed".into());
        write(&overrides);
        assert_eq!(read(), overrides, "the edit landed and the removed entry left");
        assert!(crate::db::path_in(&state.dir).is_file());
    }

    #[test]
    fn taking_the_debounce_orders_submission_before_the_next_switch() {
        let _lock = crate::store::test_env_lock();
        // Install the waiting snapshot directly so only this test can claim it.
        let path = std::env::temp_dir().join(format!("baaz-debounce-{}.db", uuid::Uuid::new_v4()));
        *SOON.lock().unwrap() = Some((path.clone(), Overrides::new()));
        CHECK_SUBMISSION.with(|check| check.set(true));
        take_soon();
        CHECK_SUBMISSION.with(|check| check.set(false));
        crate::db::flush();
        let _ = std::fs::remove_file(path);
    }

    /// `save_soon` writes nothing at once; a flush lands it.
    #[test]
    fn a_delayed_save_lands_on_flush_and_not_before() {
        let _state = TempState::new("soon");
        let overrides = Overrides::from([("s".to_owned(), SessionMeta { pinned: true, ..SessionMeta::default() })]);
        save_soon(&overrides);
        crate::db::flush();
        assert!(!stored(), "nothing is written synchronously");
        flush();
        assert_eq!(read(), overrides);
    }

    /// the title ladder reads one row — name, chain title,
    /// generated title, the provider's title, the first prompt, the derived
    /// title — and skips blanks.
    #[test]
    fn the_title_ladder_reads_one_row() {
        let full = SessionMeta {
            name: Some("Name".into()),
            handoff_title: Some("Chain".into()),
            generated_title: Some("Generated".into()),
            provider_title: Some("Provider".into()),
            first_prompt: Some("First prompt".into()),
            derived_title: Some("Derived".into()),
            ..SessionMeta::default()
        };
        assert_eq!(full.title(), Some("Name"));
        let rungs = ["Chain", "Generated", "Provider", "First prompt", "Derived"];
        let mut meta = SessionMeta { name: Some("   ".into()), ..full.clone() };
        for (rung, expected) in rungs.iter().enumerate() {
            assert_eq!(meta.title(), Some(*expected), "rung {rung}");
            match rung {
                0 => meta.handoff_title = None,
                1 => meta.generated_title = None,
                2 => meta.provider_title = None,
                3 => meta.first_prompt = None,
                _ => meta.derived_title = None,
            }
        }
        assert_eq!(meta.title(), None);
        // And the whole ladder survives the row's round trip.
        let _state = TempState::new("ladder");
        write(&Overrides::from([("t".to_owned(), full.clone())]));
        assert_eq!(read()["t"].title(), Some("Name"));
    }

    #[test]
    fn the_new_fields_round_trip_as_camel_case() {
        let meta = SessionMeta {
            pinned: true,
            archived: true,
            last_summary: Some("did a thing".into()),
            project: Some("6d0e".into()),
            ..SessionMeta::default()
        };
        let text = serde_json::to_string(&meta).unwrap();
        assert!(text.contains("\"pinned\":true"));
        assert!(text.contains("\"archived\":true"));
        assert!(text.contains("\"lastSummary\":\"did a thing\""));
        assert!(text.contains("\"project\":\"6d0e\""));
        let back: SessionMeta = serde_json::from_str(&text).unwrap();
        assert_eq!(back, meta);
        // Old files without the fields still read.
        let old: SessionMeta = serde_json::from_str("{\"hidden\":true}").unwrap();
        assert!(!old.pinned && !old.archived && old.last_summary.is_none() && old.project.is_none());
    }

    #[test]
    fn the_right_pane_state_round_trips_as_camel_case() {
        let meta = SessionMeta {
            right: Some(RightState {
                open: true,
                kind: crate::layout::RightKind::Changes,
                files_preview: Some("Cargo.toml".into()),
                files_selected: Some("Cargo.toml".into()),
                files_expanded: vec!["src".into()],
                lower: None,
                split: None,
            }),
            ..SessionMeta::default()
        };
        let text = serde_json::to_string(&meta).unwrap();
        assert!(text.contains("\"right\":{"));
        assert!(text.contains("\"open\":true"));
        assert!(text.contains("\"kind\":\"changes\""));
        assert!(text.contains("\"filesPreview\":\"Cargo.toml\""));
        assert!(text.contains("\"filesSelected\":\"Cargo.toml\""));
        assert!(text.contains("\"filesExpanded\":[\"src\"]"));
        let back: SessionMeta = serde_json::from_str(&text).unwrap();
        assert_eq!(back, meta);
        // Old files without the pane still read, showing the pane closed.
        let old: SessionMeta = serde_json::from_str("{\"hidden\":true}").unwrap();
        assert!(old.right.is_none());
    }

    /// the lower pane and its divider ride the session's
    /// record when set, are absent when not, and a record written before
    /// them (or with a kind this build does not know) still reads.
    #[test]
    fn the_lower_pane_round_trips_and_old_records_read() {
        let with = RightState {
            open: true,
            kind: crate::layout::RightKind::Browser,
            lower: Some(crate::layout::RightKind::Terminal),
            split: Some(0.4),
            ..RightState::default()
        };
        let text = serde_json::to_string(&with).unwrap();
        assert!(text.contains("\"lower\":\"terminal\"") && text.contains("\"split\":0.4"), "{text}");
        assert_eq!(serde_json::from_str::<RightState>(&text).unwrap(), with);
        let without = RightState { open: true, kind: crate::layout::RightKind::Terminal, ..RightState::default() };
        let text = serde_json::to_string(&without).unwrap();
        assert!(!text.contains("lower") && !text.contains("split"), "no lower pane writes none: {text}");
        assert_eq!(serde_json::from_str::<RightState>(&text).unwrap(), without);
        // An old record: no lower pane.
        let old: RightState = serde_json::from_str("{\"open\":true,\"kind\":\"files\",\"filesExpanded\":[\"src\"]}").unwrap();
        assert_eq!((old.lower, old.split, old.kind), (None, None, crate::layout::RightKind::Files));
        // A newer build's kind below reads as none; the rest stands.
        let newer: RightState = serde_json::from_str("{\"open\":true,\"kind\":\"changes\",\"lower\":\"hologram\"}").unwrap();
        assert_eq!((newer.open, newer.kind, newer.lower), (true, crate::layout::RightKind::Changes, None));
    }


    #[test]
    fn a_shell_command_loses_its_prompt_but_keeps_its_words() {
        assert_eq!(shell_title("!cargo test -q").as_deref(), Some("cargo test -q"));
        assert_eq!(shell_title("  $ ls  ").as_deref(), Some("ls"));
        assert_eq!(shell_title("  !  "), None);
    }

    fn user_turn(text: &str) -> aui_protocol::Turn {
        aui_protocol::Turn::User {
            id: "t-user".into(),
            text: text.into(),
            attachments: Vec::new(),
            mentions: Vec::new(),
            timestamp: None,
        }
    }

    #[test]
    fn the_first_user_prompt_names_the_session_not_a_later_one() {
        // Oldest submission first, as the fold's map orders them: the title
        // is what the person said first, never the newest send.
        let title = first_user_title(&["Explain how this project is laid out", "and then refactor it"], &[]);
        assert_eq!(title.as_deref(), Some("Explain how this project is laid out"));
    }

    #[test]
    fn an_earlier_submission_beats_an_earlier_folded_turn() {
        let turns = vec![user_turn("folded words")];
        let title = first_user_title(&["typed words"], &turns);
        assert_eq!(title.as_deref(), Some("typed words"));
    }

    #[test]
    fn a_folded_first_turn_names_a_session_that_recorded_nothing() {
        // Replays and restarts record no submissions: the earliest folded
        // user turn is the title, first line only.
        let turns = vec![user_turn("Run the shell command `ls`\nthen describe README"), user_turn("second")];
        let title = first_user_title(&[], &turns);
        assert_eq!(title.as_deref(), Some("Run the shell command `ls`"));
    }

    #[test]
    fn shell_invocations_are_not_user_prose() {
        // `!ls` went through the shell hatch, not a turn: it must not win
        // the user slot (the shell fallback names that session instead).
        let title = first_user_title(&["!ls -la"], &[]);
        assert_eq!(title, None);
        // ...but a real first prompt ahead of one still does.
        let title = first_user_title(&["what does this do", "!ls -la"], &[]);
        assert_eq!(title.as_deref(), Some("what does this do"));
    }

    #[test]
    fn a_derived_title_is_one_row_long() {
        let long = "word ".repeat(60);
        let title = first_user_title(&[long.as_str()], &[]).expect("a title");
        // The row's own convention (sidebar `one_line`): 80 cells, elided.
        assert_eq!(title.chars().count(), 80);
        assert!(title.ends_with('\u{2026}'));
        // First line only, with the whitespace collapsed.
        let title = first_user_title(&["  why   does   this   panic  \nsecond line"], &[]);
        assert_eq!(title.as_deref(), Some("why does this panic"));
    }

    #[test]
    fn blank_submissions_and_silence_are_no_title() {
        assert_eq!(first_user_title(&["   "], &[]), None);
        assert_eq!(first_user_title(&[], &[]), None);
        assert_eq!(first_user_title(&[], &[user_turn("  ")]), None);
    }

}
