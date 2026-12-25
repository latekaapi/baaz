//! Bring back a generation [`crate::state::prepare`] set aside (A-069).
//!
//! A state folder an older build wrote is moved whole into
//! `<state>/pre-91-<date>/` on the first launch of a newer one, and a fresh
//! state starts. Nothing is lost, but nothing in the window said so: the
//! person saw an empty app. This module is what the window offers instead:
//!
//! * [`kept`] names the newest set-aside generation that holds sessions or
//!   projects and has not been brought back, with its counts — what the
//!   launch notice (told once, [`mark_told`]) and Settings › Data say;
//! * [`request`] records the person's "Bring it back"; the window then
//!   relaunches, because the merge must run before any store opens;
//! * [`run_requested`], called by `main` once the instance lock is held and
//!   before the database writer starts, does the merge ([`restore`]) and
//!   forgets the request.
//!
//! The merge copies, never moves: the archive stays as it was, a backup.
//! It adds only what the current state lacks — a session already here (by
//! provider and id) keeps its rows, a file already here is not overwritten —
//! so running it twice adds nothing.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The person's "Bring it back", waiting for the next launch.
const REQUEST: &str = "restore-request";
/// Which set-aside generations were brought back or told of, by name.
pub(crate) const LEDGER: &str = "kept-generations.json";

/// Provider files and per-session folders the merge copies when absent.
/// Each provider home keeps its own transcripts here; the rest are keyed by
/// a session id. Baaz's `transcript.db` is not among them: it is rebuilt from
/// the provider files on the first reopen, and its format changed.
const COPIED: &[&str] = &[
    "claude-home/projects",
    "codex-home/sessions",
    "codex-home/archived_sessions",
    "notes",
    "sent",
    "memory-marks",
    "agent-shots",
    "task-screens",
];

/// Tables whose rows carry no session key and copy as they stand. `meta`,
/// `acp_agent`, the import journal (an Undo of an old import would remove
/// restored rows) and `task_outbox` (effects of runs long finished; its ids
/// are a sequence that would collide) are not copied.
const PLAIN_TABLES: &[&str] = &["task", "goal", "branch", "opened", "usage_daily"];

/// A generation set aside and not brought back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    /// `<state>/pre-91-<date>`.
    pub archive: PathBuf,
    /// Sessions its list showed (side sessions and hidden rows not counted).
    pub sessions: usize,
    /// Projects it had adopted.
    pub projects: usize,
    /// The launch notice told of it once already; Settings › Data still
    /// offers it.
    pub told: bool,
}

/// What one merge added.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restored {
    pub sessions: usize,
    pub projects: usize,
    pub files: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Ledger {
    #[serde(default)]
    restored: Vec<String>,
    #[serde(default)]
    told: Vec<String>,
}

fn read_ledger(dir: &Path) -> Ledger {
    fs::read(dir.join(LEDGER)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn write_ledger(dir: &Path, ledger: &Ledger) -> io::Result<()> {
    write_atomic(&dir.join(LEDGER), &serde_json::to_vec_pretty(ledger).map_err(io::Error::other)?)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    fs::write(&temp, bytes)?;
    fs::rename(&temp, path)
}

fn name_of(archive: &Path) -> String {
    archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Every set-aside generation under `dir`, newest first.
fn archives(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && crate::state::archive_name(&entry.file_name()) {
            found.push(entry.path());
        }
    }
    // `pre-91-2026-12-09-1` was made after `pre-91-2026-12-09`.
    found.sort_by_key(|path| {
        let name = name_of(path);
        let date = name.get(7..17).unwrap_or_default().to_owned();
        let n: u32 = name.get(18..).and_then(|n| n.parse().ok()).unwrap_or(0);
        (date, n)
    });
    found.reverse();
    Ok(found)
}

/// The sessions a generation's list showed. Any failure reads as none: the
/// notice is an offer, never a reason not to start.
fn count_sessions(archive: &Path) -> usize {
    let db = archive.join(crate::db::FILE_NAME);
    if !db.is_file() {
        return 0;
    }
    let counted = crate::state::inspect_database(&db, |conn| {
        conn.query_row(
            "SELECT count(*) FROM session WHERE hidden = 0 AND side_session = 0 AND (has_meta = 1 OR has_record = 1)",
            [],
            |row| row.get::<_, i64>(0),
        )
        .or_else(|_| conn.query_row("SELECT count(*) FROM session", [], |row| row.get::<_, i64>(0)))
    });
    match counted {
        Ok(Ok(n)) => n.max(0) as usize,
        _ => 0,
    }
}

fn archived_projects(archive: &Path) -> Vec<crate::projects::Project> {
    fs::read(archive.join("projects.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| value.get("projects").cloned())
        .and_then(|rows| serde_json::from_value::<Vec<crate::projects::Project>>(rows).ok())
        .unwrap_or_default()
}

static KEPT: std::sync::Mutex<Option<Kept>> = std::sync::Mutex::new(None);

/// The last [`kept`] answer this process read: what Settings › Data shows
/// without touching the disk.
pub fn kept_cached() -> Option<Kept> {
    KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Set what [`kept_cached`] answers: a capture's fixture.
pub fn set_cached(kept: Option<Kept>) {
    *KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = kept;
}

/// The newest set-aside generation with anything to bring back that has not
/// been brought back. Blocking (it reads a copy of the archived database):
/// call it off the UI thread. Also what [`kept_cached`] answers from now on.
pub fn kept(dir: &Path) -> io::Result<Option<Kept>> {
    let found = find_kept(dir)?;
    set_cached(found.clone());
    Ok(found)
}

fn find_kept(dir: &Path) -> io::Result<Option<Kept>> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let ledger = read_ledger(dir);
    for archive in archives(dir)? {
        let name = name_of(&archive);
        if ledger.restored.contains(&name) {
            continue;
        }
        let sessions = count_sessions(&archive);
        let projects = archived_projects(&archive).len();
        if sessions == 0 && projects == 0 {
            continue;
        }
        return Ok(Some(Kept { archive, sessions, projects, told: ledger.told.contains(&name) }));
    }
    Ok(None)
}

/// Record "Bring it back" for the next launch. The caller relaunches.
pub fn request(dir: &Path, archive: &Path) -> io::Result<()> {
    write_atomic(&dir.join(REQUEST), name_of(archive).as_bytes())
}

/// Record that the launch notice told of this generation: it is told once.
pub fn mark_told(dir: &Path, archive: &Path) -> io::Result<()> {
    let mut ledger = read_ledger(dir);
    let name = name_of(archive);
    if !ledger.told.contains(&name) {
        ledger.told.push(name);
    }
    write_ledger(dir, &ledger)
}

static LAST_RUN: std::sync::Mutex<Option<Restored>> = std::sync::Mutex::new(None);

/// What this launch's [`run_requested`] brought back, once: the window says
/// so after the relaunch.
pub fn take_last_run() -> Option<Restored> {
    LAST_RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
}

/// Run a waiting request: `None` when there was none. The request is
/// forgotten before the merge, so a merge that fails is not retried on every
/// launch; the notice offers it again, and the merge is safe to repeat.
pub fn run_requested(dir: &Path) -> Option<io::Result<Restored>> {
    let path = dir.join(REQUEST);
    let name = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    let name = name.trim();
    let archive = dir.join(name);
    if !crate::state::archive_name(std::ffi::OsStr::new(name)) || name.contains('/') || !archive.is_dir() {
        return Some(Err(io::Error::other(format!("no kept generation named {name:?}"))));
    }
    let result = restore(dir, &archive);
    if let Ok(restored) = &result {
        *LAST_RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(restored.clone());
    }
    set_cached(None);
    Some(result)
}

/// Merge `archive` into the current state at `dir`. Must run before the
/// database writer opens `baaz.db` (it opens its own connection), on a
/// state this build has opened before (its `baaz.db` at the current schema).
pub fn restore(dir: &Path, archive: &Path) -> io::Result<Restored> {
    let mut out = Restored::default();
    let (added, remap) = merge_projects(dir, archive)?;
    out.projects = added;
    out.sessions = merge_database(dir, archive, &remap)?;
    for rel in COPIED {
        out.files += copy_missing(&archive.join(rel), &dir.join(rel))?;
    }
    let mut ledger = read_ledger(dir);
    let name = name_of(archive);
    if !ledger.restored.contains(&name) {
        ledger.restored.push(name);
    }
    write_ledger(dir, &ledger)?;
    Ok(out)
}

/// Adopt the archive's projects the current state lacks. A project whose
/// folder is already adopted here under another id keeps the current id, and
/// the returned map sends the archived id to it.
fn merge_projects(dir: &Path, archive: &Path) -> io::Result<(usize, HashMap<String, String>)> {
    let old = archived_projects(archive);
    if old.is_empty() {
        return Ok((0, HashMap::new()));
    }
    let path = dir.join("projects.json");
    let mut current: crate::projects::Projects = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(e),
    };
    let mut remap = HashMap::new();
    let mut added = 0;
    for project in old {
        if current.find(&project.id).is_some() {
            continue;
        }
        if let Some(here) = current.find_by_root(&project.root) {
            remap.insert(project.id.clone(), here.id.clone());
            continue;
        }
        current.projects.push(project);
        added += 1;
    }
    if added > 0 {
        write_atomic(&path, &serde_json::to_vec_pretty(&current).map_err(io::Error::other)?)?;
    }
    Ok((added, remap))
}

fn columns(conn: &rusqlite::Connection, schema: &str, table: &str) -> rusqlite::Result<Vec<String>> {
    let mut statement = conn.prepare("SELECT name FROM pragma_table_info(?1, ?2)")?;
    let names = statement.query_map([table, schema], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(names)
}

/// Columns both generations have, in the current table's order.
fn shared(conn: &rusqlite::Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    let old: HashSet<String> = columns(conn, "old", table)?.into_iter().collect();
    Ok(columns(conn, "main", table)?.into_iter().filter(|c| old.contains(c)).collect())
}

/// The archived `baaz.db`, read through a private copy (the archive is never
/// opened for writing, and SQLite's WAL recovery would write to it).
fn merge_database(dir: &Path, archive: &Path, remap: &HashMap<String, String>) -> io::Result<usize> {
    let source = archive.join(crate::db::FILE_NAME);
    if !source.is_file() {
        return Ok(0);
    }
    let scratch = dir.join(format!(".restore-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&scratch)?;
    let result = (|| {
        let snapshot = scratch.join("archived.db");
        fs::copy(&source, &snapshot)?;
        for suffix in ["-wal", "-journal"] {
            let side = crate::state::sidecar(&source, suffix);
            if side.is_file() {
                fs::copy(&side, crate::state::sidecar(&snapshot, suffix))?;
            }
        }
        // Fold the WAL into the copy, so the attach below reads one file.
        rusqlite::Connection::open(&snapshot)
            .and_then(|c| c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;"))
            .map_err(io::Error::other)?;
        // A plain connection, not the writer's `open_at`: the writer has not
        // started (`main` runs this first), and `open_at` would stamp the
        // file open for the unclean-exit check this connection never clears.
        let current = crate::db::path_in(dir);
        if !current.is_file() {
            return Err(io::Error::other("this state has no baaz.db yet"));
        }
        let mut conn = rusqlite::Connection::open(&current).map_err(io::Error::other)?;
        conn.execute_batch("PRAGMA foreign_keys = ON;").map_err(io::Error::other)?;
        let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0)).map_err(io::Error::other)?;
        if version != crate::db::schema::VERSION {
            return Err(io::Error::other(format!("this state's baaz.db is at version {version}, not {}", crate::db::schema::VERSION)));
        }
        merge_rows(&mut conn, &snapshot, remap).map_err(io::Error::other)
    })();
    fs::remove_dir_all(&scratch)?;
    result
}

fn merge_rows(conn: &mut rusqlite::Connection, snapshot: &Path, remap: &HashMap<String, String>) -> rusqlite::Result<usize> {
    conn.execute("ATTACH DATABASE ?1 AS old", [snapshot.to_string_lossy()])?;
    let tables: HashSet<String> = {
        let mut statement = conn.prepare("SELECT name FROM old.sqlite_schema WHERE type = 'table'")?;
        let names = statement.query_map([], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
        names
    };
    let added = (|| {
        let tx = conn.transaction()?;
        // Worktrees whose folder is still there; a session in one that is
        // gone keeps its folder path and loses only the worktree link.
        if tables.contains("worktree") {
            let rows: Vec<(String, String)> = {
                let mut statement = tx.prepare("SELECT id, path FROM old.worktree")?;
                let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
                rows
            };
            let cols = shared(&tx, "worktree")?.join(", ");
            for (id, path) in rows {
                if Path::new(&path).is_dir() {
                    tx.execute(&format!("INSERT OR IGNORE INTO main.worktree({cols}) SELECT {cols} FROM old.worktree WHERE id = ?1"), [&id])?;
                }
            }
        }
        if !tables.contains("session") {
            tx.commit()?;
            return Ok(0);
        }
        let cols = shared(&tx, "session")?;
        let select: Vec<String> = cols
            .iter()
            .map(|c| match c.as_str() {
                "worktree_id" => "CASE WHEN worktree_id IN (SELECT id FROM main.worktree) THEN worktree_id END".to_owned(),
                other => other.to_owned(),
            })
            .collect();
        let new_ids: Vec<String> = {
            let mut statement = tx.prepare(
                "SELECT o.id FROM old.session o WHERE NOT EXISTS (SELECT 1 FROM main.session m
                   WHERE m.provider_key = o.provider_key AND m.provider_session_id = o.provider_session_id)",
            )?;
            let ids = statement.query_map([], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
            ids
        };
        tx.execute(
            &format!("INSERT OR IGNORE INTO main.session({}) SELECT {} FROM old.session", cols.join(", "), select.join(", ")),
            [],
        )?;
        // A session the provider-history import already brought in keeps its
        // row; the names, pins and projects the person gave it come back.
        tx.execute(
            "UPDATE main.session SET
                 name = coalesce(main.session.name, o.name),
                 project_id = coalesce(main.session.project_id, o.project_id),
                 pinned = max(main.session.pinned, o.pinned),
                 has_meta = max(main.session.has_meta, o.has_meta)
             FROM old.session o
             WHERE main.session.provider_key = o.provider_key AND main.session.provider_session_id = o.provider_session_id
               AND main.session.id != o.id",
            [],
        )?;
        for (from, to) in remap {
            tx.execute("UPDATE main.session SET project_id = ?2 WHERE project_id = ?1", [from, to])?;
        }
        // Rows keyed by Baaz's own session uuid follow the session to
        // whichever uuid it has here.
        for table in ["turn", "attachment"] {
            if !tables.contains(table) {
                continue;
            }
            let cols: Vec<String> = shared(&tx, table)?.into_iter().filter(|c| c != "session_id").collect();
            let picked: Vec<String> = cols.iter().map(|c| format!("t.{c}")).collect();
            tx.execute(
                &format!(
                    "INSERT OR IGNORE INTO main.{table}(session_id, {}) SELECT m.id, {} FROM old.{table} t
                     JOIN old.session o ON o.id = t.session_id
                     JOIN main.session m ON m.provider_key = o.provider_key AND m.provider_session_id = o.provider_session_id",
                    cols.join(", "),
                    picked.join(", ")
                ),
                [],
            )?;
        }
        // A folder's prompt history comes back only where this state has
        // none: two histories' ordinals would interleave.
        if tables.contains("prompt_history") {
            let cols = shared(&tx, "prompt_history")?.join(", ");
            tx.execute(
                &format!(
                    "INSERT OR IGNORE INTO main.prompt_history({cols}) SELECT {cols} FROM old.prompt_history
                     WHERE workspace_path NOT IN (SELECT workspace_path FROM main.prompt_history)"
                ),
                [],
            )?;
        }
        for table in PLAIN_TABLES {
            if !tables.contains(*table) {
                continue;
            }
            let cols = shared(&tx, table)?.join(", ");
            tx.execute(&format!("INSERT OR IGNORE INTO main.{table}({cols}) SELECT {cols} FROM old.{table}"), [])?;
        }
        let shown: usize = new_ids
            .iter()
            .map(|id| {
                tx.query_row(
                    "SELECT count(*) FROM main.session WHERE id = ?1 AND hidden = 0 AND side_session = 0",
                    [id],
                    |row| row.get::<_, i64>(0),
                )
            })
            .sum::<rusqlite::Result<i64>>()? as usize;
        tx.commit()?;
        Ok(shown)
    })();
    conn.execute("DETACH DATABASE old", [])?;
    added
}

/// Copy every regular file under `from` to the same place under `to` when
/// nothing is there. Links are skipped (a provider home linked whole files
/// of the person's own). Returns the files copied.
fn copy_missing(from: &Path, to: &Path) -> io::Result<usize> {
    let Ok(meta) = fs::symlink_metadata(from) else { return Ok(0) };
    if meta.file_type().is_symlink() {
        return Ok(0);
    }
    if meta.is_file() {
        if fs::symlink_metadata(to).is_ok() {
            return Ok(0);
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(from, to)?;
        return Ok(1);
    }
    let mut copied = 0;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        copied += copy_missing(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("baaz-restore-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const PRE91_SCHEMA: &str = include_str!("../../../fixtures/state/pre91-baaz.sql");

    /// A pre-91 state folder, made by hand from the old schema: two shown
    /// sessions (Codex and Claude Code) in one project, one side session,
    /// their turns, a goal, and each provider's transcript file. A folder an
    /// old build left behind.
    fn pre91_state(root: &Path, project_root: &Path) {
        fs::create_dir_all(root).unwrap();
        let conn = rusqlite::Connection::open(root.join("baaz.db")).unwrap();
        conn.execute_batch(PRE91_SCHEMA).unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO session(provider_key, provider_session_id, id, project_id, workspace_path, name, pinned, has_meta, has_record, created_at, updated_at, turns, created_by)
               VALUES ('codex', 'cx-1', 'u-1', 'p-old', '{w}', 'Tally audit', 1, 1, 1, 10, 20, 2, 'baaz'),
                      ('claude-code', 'cc-1', 'u-2', 'p-old', '{w}', 'Plan the import', 0, 1, 1, 11, 21, 1, 'baaz'),
                      ('codex', 'cx-side', 'u-3', NULL, '{w}', NULL, 0, 1, 1, 12, 22, 1, 'baaz');
             UPDATE session SET side_session = 1, hidden = 1 WHERE id = 'u-3';
             INSERT INTO turn(session_id, turn_id, role, account_id, display_text) VALUES ('u-1', 't-1', 'user', NULL, 'hello'), ('u-1', 't-2', 'assistant', NULL, 'hi');
             INSERT INTO goal(session, state, record, updated_at) VALUES ('cx-1', 'met', '{{}}', 30);",
            w = project_root.display()
        ))
        .unwrap();
        drop(conn);
        // A pre-91 marker the retire check reads on its own.
        fs::write(root.join("session-meta.json"), "{}").unwrap();
        fs::write(
            root.join("projects.json"),
            serde_json::json!({"version": 1, "projects": [
                {"id": "p-old", "root": project_root, "name": "repo", "colour": 2, "pinned": true, "addedAt": "2026-12-01T00:00:00Z"}
            ]})
            .to_string(),
        )
        .unwrap();
        let claude = root.join("claude-home/projects/-repo");
        fs::create_dir_all(&claude).unwrap();
        fs::write(claude.join("cc-1.jsonl"), "{\"type\":\"user\"}\n").unwrap();
        let codex = root.join("codex-home/sessions/2026/12/04");
        fs::create_dir_all(&codex).unwrap();
        fs::write(codex.join("rollout-2026-12-04T10-00-00-cx-1.jsonl"), "{}\n").unwrap();
        // A whole linked file of the person's own: never copied.
        std::os::unix::fs::symlink("/etc/hosts", root.join("codex-home/sessions/linked.jsonl")).unwrap();
    }

    fn sessions(dir: &Path) -> Vec<(String, Option<String>, Option<String>, bool)> {
        let conn = crate::db::as_writer(|| crate::db::open_at(&crate::db::path_in(dir))).unwrap();
        let mut statement = conn
            .prepare("SELECT provider_session_id, name, project_id, pinned FROM session ORDER BY provider_session_id")
            .unwrap();
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        rows
    }

    #[test]
    fn a_set_aside_generation_is_offered_with_its_counts_and_comes_back_whole() {
        let scratch = Scratch::new();
        let state = scratch.0.join("state");
        let project = scratch.0.join("repo");
        fs::create_dir_all(&project).unwrap();
        pre91_state(&state, &project);

        // The launch that sets it aside, then the fresh state's first open.
        let archive = crate::state::prepare(&state).unwrap().expect("a pre-91 folder is set aside");
        drop(crate::db::as_writer(|| crate::db::open_at(&crate::db::path_in(&state))).unwrap());
        assert!(sessions(&state).is_empty(), "the fresh state starts empty");

        let offered = kept(&state).unwrap().expect("the set-aside generation is offered");
        assert_eq!((offered.archive.clone(), offered.sessions, offered.projects, offered.told), (archive.clone(), 2, 1, false));

        request(&state, &archive).unwrap();
        let restored = run_requested(&state).expect("a request was waiting").unwrap();
        assert_eq!((restored.sessions, restored.projects), (2, 1));
        assert!(run_requested(&state).is_none(), "the request is forgotten once run");

        let rows = sessions(&state);
        assert_eq!(
            rows,
            vec![
                ("cc-1".into(), Some("Plan the import".into()), Some("p-old".into()), false),
                ("cx-1".into(), Some("Tally audit".into()), Some("p-old".into()), true),
                ("cx-side".into(), None, None, false),
            ],
            "titles, pins and projects come back"
        );
        let projects: crate::projects::Projects = serde_json::from_slice(&fs::read(state.join("projects.json")).unwrap()).unwrap();
        assert_eq!(projects.projects.iter().map(|p| (p.id.as_str(), p.name.as_str())).collect::<Vec<_>>(), vec![("p-old", "repo")]);
        assert!(state.join("claude-home/projects/-repo/cc-1.jsonl").is_file(), "Claude Code's transcript is back where it resumes from");
        assert!(state.join("codex-home/sessions/2026/12/04/rollout-2026-12-04T10-00-00-cx-1.jsonl").is_file());
        assert!(!state.join("codex-home/sessions/linked.jsonl").exists(), "a link is never copied");
        assert!(archive.join("claude-home/projects/-repo/cc-1.jsonl").is_file(), "the archive keeps its files");

        let conn = crate::db::as_writer(|| crate::db::open_at(&crate::db::path_in(&state))).unwrap();
        let turns: i64 = conn.query_row("SELECT count(*) FROM turn", [], |r| r.get(0)).unwrap();
        let goals: i64 = conn.query_row("SELECT count(*) FROM goal WHERE session = 'cx-1'", [], |r| r.get(0)).unwrap();
        assert_eq!((turns, goals), (2, 1), "turns and the goal come back");
        drop(conn);

        assert!(kept(&state).unwrap().is_none(), "a generation brought back is not offered again");
        let again = restore(&state, &archive).unwrap();
        assert_eq!(again, Restored::default(), "running it twice adds nothing");
        assert_eq!(sessions(&state).len(), 3);
    }

    #[test]
    fn a_session_already_here_keeps_its_row_and_gets_its_name_back() {
        let scratch = Scratch::new();
        let state = scratch.0.join("state");
        let project = scratch.0.join("repo");
        fs::create_dir_all(&project).unwrap();
        pre91_state(&state, &project);
        let archive = crate::state::prepare(&state).unwrap().unwrap();
        // The provider-history import found cx-1 first, under its own uuid,
        // and the person adopted the same folder again under a new id.
        let conn = crate::db::as_writer(|| crate::db::open_at(&crate::db::path_in(&state))).unwrap();
        conn.execute(
            "INSERT INTO session(provider_key, provider_session_id, id, origin, has_record) VALUES ('codex', 'cx-1', 'new-uuid', 'imported', 1)",
            [],
        )
        .unwrap();
        drop(conn);
        fs::write(
            state.join("projects.json"),
            serde_json::json!({"version": 1, "projects": [{"id": "p-new", "root": project, "name": "repo"}]}).to_string(),
        )
        .unwrap();
        let restored = restore(&state, &archive).unwrap();
        assert_eq!((restored.sessions, restored.projects), (1, 0), "only Claude Code's session is new; the folder is adopted already");
        let rows = sessions(&state);
        assert!(rows.contains(&("cx-1".into(), Some("Tally audit".into()), Some("p-new".into()), true)), "{rows:?}");
        assert!(rows.contains(&("cc-1".into(), Some("Plan the import".into()), Some("p-new".into()), false)), "{rows:?}");
        let conn = crate::db::as_writer(|| crate::db::open_at(&crate::db::path_in(&state))).unwrap();
        let turns: i64 = conn.query_row("SELECT count(*) FROM turn WHERE session_id = 'new-uuid'", [], |r| r.get(0)).unwrap();
        assert_eq!(turns, 2, "the turns follow the session to the uuid it has here");
    }

    #[test]
    fn the_notice_is_told_once_and_settings_keeps_the_offer() {
        let scratch = Scratch::new();
        let state = scratch.0.join("state");
        let project = scratch.0.join("repo");
        fs::create_dir_all(&project).unwrap();
        pre91_state(&state, &project);
        let archive = crate::state::prepare(&state).unwrap().unwrap();
        mark_told(&state, &archive).unwrap();
        let offered = kept(&state).unwrap().expect("Settings › Data still offers it");
        assert!(offered.told);
    }

    #[test]
    fn an_empty_state_has_nothing_to_offer() {
        let scratch = Scratch::new();
        assert_eq!(kept(&scratch.0).unwrap(), None);
        assert!(run_requested(&scratch.0).is_none());
    }
}
