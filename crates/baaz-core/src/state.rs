//! Select the state generation before opening a store.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

const OLD_FILES: &[&str] = &[
    "session-meta.json", "session-cache.json", "sessions.json", "provider-sessions.json",
    "history.json", "import-journal.json", "session-migration-journal.json",
    "session-list-cache.json", "index-cache.json", "search.db", "search.db-wal", "search.db-shm",
    "session-migration.consented", "session-migration.dismissed",
];

fn kind(path: &Path) -> io::Result<Option<fs::FileType>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta.file_type())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn open_file(path: &Path) -> io::Result<File> {
    File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)
}

pub(crate) fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Consult SQLite's committed WAL view without letting recovery write to the
/// original shared-memory file. The snapshot owns all three SQLite files.
/// A damaged header has no known version and stays with the crash repair.
fn database_is_old(path: &Path, supported: impl Fn(i32) -> bool) -> io::Result<bool> {
    let wal = sidecar(path, "-wal");
    let shm = sidecar(path, "-shm");
    let journal = sidecar(path, "-journal");
    for file in [path, &wal, &shm, &journal] {
        if kind(file)?.is_some_and(|t| !t.is_file()) {
            return Ok(true);
        }
    }
    if kind(path)?.is_none() {
        return Ok(kind(&wal)?.is_some() || kind(&shm)?.is_some() || kind(&journal)?.is_some());
    }
    let mut file = open_file(path)?;
    if file.metadata()?.len() == 0 {
        return Ok(true);
    }
    let mut header = [0; 64];
    match file.read_exact(&mut header) {
        Ok(()) if header.starts_with(b"SQLite format 3\0") => {}
        Ok(()) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
        Err(e) => return Err(e),
    }
    if (kind(&wal)?.is_none() || fs::metadata(&wal)?.len() == 0) && kind(&journal)?.is_none() {
        return Ok(!supported(i32::from_be_bytes(header[60..64].try_into().unwrap())));
    }
    let version = inspect_database(path, |conn| conn.pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0)))?;
    match version {
        Ok(version) => Ok(!supported(version)),
        Err(error) if is_corruption(&error) => Ok(false),
        Err(error) => Err(io::Error::other(error)),
    }
}

pub(crate) fn is_corruption(error: &rusqlite::Error) -> bool {
    matches!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase))
}

/// SQLite identifies open databases by inode. Independent files keep the
/// inspection connection from sharing the live connection's WAL index.
pub(crate) fn inspect_database<T>(
    path: &Path, read: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>,
) -> io::Result<rusqlite::Result<T>> {
    let scratch = path.with_file_name(format!(".db-check-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&scratch)?;
    let result = (|| {
        let probe = scratch.join("snapshot.db");
        let copy = |from: &Path, to: &Path| -> io::Result<()> {
            fs::copy(from, to)?;
            fs::set_permissions(to, fs::Permissions::from_mode(0o600))
        };
        copy(path, &probe)?;
        for suffix in ["-wal", "-journal"] {
            let source = sidecar(path, suffix);
            if kind(&source)?.is_some_and(|t| t.is_file()) {
                copy(&source, &sidecar(&probe, suffix))?;
            }
        }
        Ok(rusqlite::Connection::open_with_flags(&probe, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .and_then(|conn| read(&conn)))
    })();
    fs::remove_dir_all(scratch)?;
    result
}

fn stored_json(path: &Path) -> io::Result<Option<serde_json::Value>> {
    if !kind(path)?.is_some_and(|t| t.is_file()) {
        return Ok(None);
    }
    match serde_json::from_reader(open_file(path)?) {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.is_io() => Err(io::Error::other(e)),
        Err(_) => Ok(None),
    }
}

fn retired_projects(path: &Path) -> io::Result<bool> {
    let Some(serde_json::Value::Object(projects)) = stored_json(path)? else { return Ok(false) };
    let old_picks = |p: &serde_json::Value| ["modelId", "effort", "approvalMode"].iter().any(|k| p.get(k).is_some());
    Ok((projects.get("version").is_none() && projects.contains_key("projects"))
        || projects.get("version").and_then(|v| v.as_u64()) == Some(0)
        || projects.get("lastPicks").is_some_and(old_picks)
        || projects.get("projects").and_then(|rows| rows.as_array()).into_iter().flatten()
            .any(|row| row.get("defaults").is_some_and(old_picks)))
}

fn retired_preferences(dir: &Path) -> io::Result<bool> {
    for suffix in ["", ".bak"] {
        if retired_projects(&dir.join(format!("projects.json{suffix}")))? {
            return Ok(true);
        }
        if let Some(layout) = stored_json(&dir.join(format!("layout.json{suffix}")))? {
            let old_kind = ["/rightKind", "/rightLower", "/sessionsPane/kind", "/sessionsPane/lower"].iter()
                .any(|path| matches!(layout.pointer(path).and_then(|v| v.as_str()), Some("diff" | "git" | "page")));
            if old_kind || layout.pointer("/agents/yourTabs").and_then(|v| v.as_str()) == Some("askFirst") {
                return Ok(true);
            }
        }
        let browser = dir.join("Browser");
        if kind(&browser)?.is_some_and(|t| t.is_dir()) {
            if let Some(tabs) = stored_json(&browser.join(format!("tabs.json{suffix}")))? {
                if tabs.get("migrated").is_some() || (tabs.get("tabs").is_some() && tabs.get("spaces").is_none()) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn retired(dir: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let original = name.strip_suffix(".bak").unwrap_or(&name);
        if OLD_FILES.contains(&original) {
            return Ok(true);
        }
        if name == "worktrees" && entry.path() != crate::worktrees::worktrees_root(dir) {
            return Ok(true);
        }
        if name == "sent" {
            if !entry.file_type()?.is_dir() {
                return Ok(true);
            }
            for item in fs::read_dir(entry.path())? {
                let item = item?;
                let name = item.file_name();
                if !item.file_type()?.is_dir() && (name.as_encoded_bytes().ends_with(b".json") || name.as_encoded_bytes().ends_with(b".json.bak")) {
                    return Ok(true);
                }
            }
        }
    }
    // These entries used to link a whole writable provider directory or file.
    // Current homes contain owned entries here and may link individual skills.
    for (home, config) in [("claude-home", "settings.json"), ("codex-home", "config.toml")] {
        let home = dir.join(home);
        if kind(&home)?.is_some_and(|t| t.is_dir()) {
            for name in ["plugins", "skills", config] {
                if kind(&home.join(name))?.is_some_and(|t| t.is_symlink()) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(database_is_old(&dir.join(crate::db::FILE_NAME), crate::db::schema::supports)?
        || database_is_old(&crate::transcripts::db_path(dir), |version| version == crate::transcripts::VERSION)?
        || retired_preferences(dir)?)
}

/// Whether the read-only import preview may consult this generation.
pub(crate) fn readable(dir: &Path) -> io::Result<bool> {
    Ok(kind(dir)?.is_some_and(|t| t.is_dir()) && pending_archive(dir)?.is_none() && !retired(dir)?)
}

pub(crate) fn archive_name(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| name.starts_with("pre-91-"))
}

pub(crate) fn lock_file(file: &File, operation: libc::c_int) -> io::Result<()> {
    // SAFETY: file owns the open descriptor throughout the operation.
    if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// A private journal names the archive to finish after an interruption.
/// Other entries, including unrelated dotfiles, are part of the original tree.
fn pending_archive(dir: &Path) -> io::Result<Option<(PathBuf, PathBuf)>> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_prefix(".state-archive-")) else { continue };
        if uuid::Uuid::parse_str(id).is_err() || !entry.file_type()?.is_file() { continue; }
        let mut bytes = Vec::new();
        open_file(&entry.path())?.take(128).read_to_end(&mut bytes)?;
        let Ok(text) = std::str::from_utf8(&bytes) else { continue };
        let Some(target) = text.strip_prefix("Baaz state archive\n") else { continue };
        if target.starts_with("pre-91-") && target[7..].bytes().all(|b| b.is_ascii_digit() || b == b'-')
            && target.len() >= 17 && kind(&dir.join(target))?.is_some_and(|t| t.is_dir()) {
            return Ok(Some((entry.path(), dir.join(target))));
        }
    }
    Ok(None)
}

fn start_archive(dir: &Path) -> io::Result<(PathBuf, PathBuf)> {
    use std::io::Write as _;
    let stem = format!("pre-91-{}", chrono::Local::now().format("%Y-%m-%d"));
    let mut name = stem.clone();
    for n in 1.. {
        match fs::create_dir(dir.join(&name)) {
            Ok(()) => break,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => name = format!("{stem}-{n}"),
            Err(e) => return Err(e),
        }
    }
    let journal = dir.join(format!(".state-archive-{}", uuid::Uuid::new_v4()));
    let mut file = File::options().write(true).create_new(true).open(&journal)?;
    write!(file, "Baaz state archive\n{name}")?;
    file.sync_all()?;
    Ok((journal, dir.join(name)))
}

/// Preserve a retired generation, including unknown files and database sidecars.
/// An interrupted rename resumes in the same archive on the next launch.
pub fn prepare(dir: &Path) -> io::Result<Option<PathBuf>> {
    if kind(dir)?.is_some_and(|t| !t.is_dir()) {
        return Err(io::Error::other("the state path must be a directory"));
    }
    fs::create_dir_all(dir)?;
    let root = open_file(dir)?;
    lock_file(&root, libc::LOCK_EX)?;
    let pending = pending_archive(dir)?;
    if pending.is_none() && !retired(dir)? {
        return Ok(None);
    }
    // A previous build may still own this state directory.
    let lock_path = dir.join("lock");
    let _old_instance = if kind(&lock_path)?.is_some_and(|t| t.is_file()) {
        let lock = open_file(&lock_path)?;
        lock_file(&lock, libc::LOCK_EX | libc::LOCK_NB)?;
        Some(lock)
    } else { None };
    let (journal, archive) = match pending {
        Some(pending) => pending,
        None => start_archive(dir)?,
    };
    for entry in fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()? {
        let name = entry.file_name();
        if entry.path() == journal || (entry.file_type()?.is_dir() && archive_name(&name)) {
            continue;
        }
        let dest = archive.join(name);
        if kind(&dest)?.is_some() {
            return Err(io::Error::other("an entry already exists in the pending state archive"));
        }
        fs::rename(entry.path(), dest)?;
    }
    open_file(&archive)?.sync_all()?;
    root.sync_all()?;
    fs::remove_file(journal)?;
    Ok(Some(archive))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("baaz-state-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Entry { Dir, File(Vec<u8>), Link(PathBuf) }

    fn tree(root: &Path) -> BTreeMap<PathBuf, Entry> {
        fn walk(root: &Path, dir: &Path, entries: &mut BTreeMap<PathBuf, Entry>) {
            for item in fs::read_dir(dir).unwrap() {
                let item = item.unwrap();
                let path = item.path();
                let kind = item.file_type().unwrap();
                let entry = if kind.is_symlink() { Entry::Link(fs::read_link(&path).unwrap()) }
                    else if kind.is_dir() { walk(root, &path, entries); Entry::Dir }
                    else { Entry::File(fs::read(&path).unwrap()) };
                entries.insert(path.strip_prefix(root).unwrap().to_owned(), entry);
            }
        }
        let mut entries = BTreeMap::new();
        walk(root, root, &mut entries);
        entries
    }

    fn open_state(root: &Path) -> (Option<PathBuf>, rusqlite::Connection, rusqlite::Connection) {
        let archive = prepare(root).unwrap();
        let db = crate::db::as_writer(|| crate::db::open_at(&crate::db::path_in(root))).unwrap();
        let transcript = crate::transcripts::open_at(&crate::transcripts::db_path(root)).unwrap();
        (archive, db, transcript)
    }

    #[test]
    fn startup_preserves_each_retired_generation_byte_for_byte() {
        for generation in 0..3 {
            let scratch = Fixture::new();
            let state = scratch.0.join("state");
            fs::create_dir_all(state.join("nested/empty")).unwrap();
            fs::write(state.join("nested/unknown"), [0, 255, 3]).unwrap();
            fs::write(state.join("lock"), b"old pid").unwrap();
            let external = scratch.0.join("external");
            fs::write(&external, b"outside").unwrap();
            std::os::unix::fs::symlink(&external, state.join("link")).unwrap();
            match generation {
                0 => {
                    // The last version and the payload have only reached the WAL.
                    let path = scratch.0.join("writer.db");
                    let writer = rusqlite::Connection::open(&path).unwrap();
                    writer.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE old(x); PRAGMA user_version=13; INSERT INTO old VALUES (42)").unwrap();
                    for suffix in ["", "-wal", "-shm"] {
                        fs::copy(sidecar(&path, suffix), sidecar(&state.join("baaz.db"), suffix)).unwrap();
                    }
                }
                1 => {
                    fs::create_dir(state.join("sent")).unwrap();
                    fs::write(state.join("sent/session.json"), b"[]").unwrap();
                    fs::write(state.join("session-meta.json"), b"{}").unwrap();
                }
                _ => {
                    let conn = rusqlite::Connection::open(state.join("transcript.db")).unwrap();
                    conn.execute_batch("CREATE TABLE meta(key, value); INSERT INTO meta VALUES ('format','1');").unwrap();
                }
            }
            let before = tree(&state);
            let (archive, db, mut transcript) = open_state(&state);
            let archive = archive.expect("a retired state is archived");
            assert_eq!(archive.file_name().unwrap().to_str().unwrap(), format!("pre-91-{}", chrono::Local::now().format("%Y-%m-%d")));
            assert_eq!(tree(&archive), before);
            crate::db::sessions::ensure_session(&db, "muse", "fresh", crate::db::sessions::ORIGIN_BAAZ).unwrap();
            crate::transcripts::write_from(&mut transcript, "codex", "fresh", "now", &[], 0).unwrap();
            assert_eq!(fs::read(external).unwrap(), b"outside");
            assert_eq!(prepare(&state).unwrap(), None);
        }
    }

    #[test]
    fn a_current_version_in_the_wal_leaves_the_original_tree_untouched() {
        let scratch = Fixture::new();
        let state = scratch.0.join("state");
        fs::create_dir(&state).unwrap();
        let path = scratch.0.join("fixture.db");
        let writer = rusqlite::Connection::open(&path).unwrap();
        writer.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE fixture(x); PRAGMA user_version=13;
            PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        writer.pragma_update(None, "user_version", crate::db::schema::VERSION).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            fs::copy(sidecar(&path, suffix), sidecar(&state.join("baaz.db"), suffix)).unwrap();
        }
        let before = tree(&state);
        assert_eq!(prepare(&state).unwrap(), None);
        assert_eq!(tree(&state), before);
    }

    #[test]
    fn acp_agent_schema_upgrade_keeps_existing_sessions_in_place() {
        let scratch = Fixture::new();
        let state = scratch.0.join("state");
        fs::create_dir(&state).unwrap();
        let path = crate::db::path_in(&state);
        let session_uuid = crate::db::as_writer(|| {
            let conn = crate::db::open_at(&path).unwrap();
            let uuid = crate::db::sessions::ensure_session(&conn, "codex", "existing", crate::db::sessions::ORIGIN_BAAZ).unwrap();
            crate::db::schema::before_usage_prices(&conn);
            conn.execute_batch("DROP TABLE claude_account; ALTER TABLE session DROP COLUMN account_id; DROP TABLE acp_agent; ALTER TABLE session DROP COLUMN acp_agent_id; ALTER TABLE branch DROP COLUMN fork; PRAGMA user_version = 14;").unwrap();
            uuid
        });
        assert_eq!(prepare(&state).unwrap(), None);
        crate::db::as_writer(|| {
            let conn = crate::db::open_at(&path).unwrap();
            let row = crate::db::sessions::exact_row(&conn, "codex", "existing").unwrap();
            assert_eq!(row, Some(session_uuid));
            let count: i64 = conn.query_row("SELECT count(*) FROM acp_agent", [], |row| row.get(0)).unwrap();
            assert_eq!(count, 0);
            conn.query_row("SELECT count(fork) FROM branch", [], |row| row.get::<_, i64>(0)).expect("14 updates through 16");
            conn.query_row("SELECT count(account_id) FROM session", [], |row| row.get::<_, i64>(0)).expect("and on to 17");
            assert_eq!(crate::claude_accounts::session_account(&conn, "existing").unwrap(), crate::claude_accounts::SessionAccount::Default);
        });
    }

    /// 15 → 16 (A-018): the branch table gains the fork a branch opened
    /// as, in place; nothing is set aside and the branch rows stay.
    #[test]
    fn branch_fork_schema_upgrade_keeps_existing_branches_in_place() {
        let scratch = Fixture::new();
        let state = scratch.0.join("state");
        fs::create_dir(&state).unwrap();
        let path = crate::db::path_in(&state);
        crate::db::as_writer(|| {
            let conn = crate::db::open_at(&path).unwrap();
            crate::db::branches::record(&conn, "b-1", "s-1", "m-1", 1).unwrap();
            crate::db::schema::before_usage_prices(&conn);
            conn.execute_batch("DROP TABLE claude_account; ALTER TABLE session DROP COLUMN account_id; ALTER TABLE branch DROP COLUMN fork; PRAGMA user_version = 15;").unwrap();
        });
        assert_eq!(prepare(&state).unwrap(), None, "a 15 is updated in place, not set aside");
        crate::db::as_writer(|| {
            let conn = crate::db::open_at(&path).unwrap();
            assert_eq!(crate::db::branches::source_of(&conn, "b-1").unwrap().as_deref(), Some("s-1"));
            let fork = provider::ForkSource { source: "s-1".into(), through_turn: Some("cut".into()), workspace: None };
            crate::db::branches::keep_fork(&conn, "b-1", &fork).unwrap();
            assert_eq!(crate::db::branches::fork_of(&conn, "b-1").unwrap(), Some(fork));
            assert!(crate::claude_accounts::list(&conn).unwrap().is_empty(), "15 updates on to 17");
        });
    }

    /// 16 → 17 (plan 95 8.3): the accounts table and `session.account_id`
    /// arrive in place; nothing is set aside, every session stays on the
    /// default account (`NULL`), and an account can be added and bound.
    #[test]
    fn claude_accounts_schema_upgrade_keeps_existing_sessions_in_place() {
        let scratch = Fixture::new();
        let state = scratch.0.join("state");
        fs::create_dir(&state).unwrap();
        let path = crate::db::path_in(&state);
        let session_uuid = crate::db::as_writer(|| {
            let conn = crate::db::open_at(&path).unwrap();
            let uuid = crate::db::sessions::ensure_session(&conn, "claude-code", "kept", crate::db::sessions::ORIGIN_BAAZ).unwrap();
            crate::db::schema::before_usage_prices(&conn);
            conn.execute_batch("DROP TABLE claude_account; ALTER TABLE session DROP COLUMN account_id; PRAGMA user_version = 16;").unwrap();
            uuid
        });
        assert_eq!(prepare(&state).unwrap(), None, "a 16 is updated in place, not set aside");
        crate::db::as_writer(|| {
            let conn = crate::db::open_at(&path).unwrap();
            assert_eq!(crate::db::sessions::exact_row(&conn, "claude-code", "kept").unwrap(), Some(session_uuid));
            let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap();
            assert_eq!(version, 18);
            assert_eq!(crate::claude_accounts::session_account(&conn, "kept").unwrap(), crate::claude_accounts::SessionAccount::Default);
            let work = crate::claude_accounts::add(&conn, "Work", 1).unwrap();
            assert!(crate::claude_accounts::bind_session(&conn, "kept", Some(&work.id)).unwrap());
        });
    }

    #[test]
    fn current_state_reopens_with_its_sessions() {
        let scratch = Fixture::new();
        let (archive, mut db, _) = open_state(&scratch.0);
        assert_eq!(archive, None);
        let mut records = crate::provider_sessions::ProviderSessionStore::new();
        let mut facts = crate::sessions::Overrides::new();
        crate::provider_sessions::upsert_open(&mut records, &mut facts, "codex", "kept", Some("/work".into()), None, None);
        let mut front = crate::db::sessions::FrontState::default();
        crate::db::sessions::save_records(&mut db, &mut front, records.clone()).unwrap();
        let uuid = crate::db::sessions::exact_row(&db, "codex", "kept").unwrap().unwrap();
        drop(db);
        let (archive, reopened, _) = open_state(&scratch.0);
        assert_eq!(archive, None);
        assert_eq!(crate::db::sessions::exact_row(&reopened, "codex", "kept").unwrap(), Some(uuid));
        let (_, loaded) = crate::db::sessions::load_front(&reopened, &mut Default::default()).unwrap();
        assert_eq!(loaded, records);
    }

    #[test]
    fn an_interrupted_archive_keeps_the_entire_original_tree() {
        let scratch = Fixture::new();
        fs::write(scratch.0.join("sessions.json"), b"old").unwrap();
        fs::write(scratch.0.join("left"), b"more").unwrap();
        let before = tree(&scratch.0);
        let (_, archive) = start_archive(&scratch.0).unwrap();
        // Even with the last retired file already moved, resume the operation.
        fs::rename(scratch.0.join("sessions.json"), archive.join("sessions.json")).unwrap();
        assert_eq!(prepare(&scratch.0).unwrap().as_ref(), Some(&archive));
        assert_eq!(tree(&archive), before);
    }

    #[test]
    fn independent_retirement_signals_each_select_a_fresh_generation() {
        for name in OLD_FILES {
            let scratch = Fixture::new();
            fs::write(scratch.0.join(name), name).unwrap();
            assert!(prepare(&scratch.0).unwrap().unwrap().join(name).exists());
        }
        for (name, value) in [
            ("projects.json", r#"{"projects":[]}"#),
            ("layout.json", r#"{"rightKind":"git"}"#),
            ("Browser/tabs.json", r#"{"migrated":[]}"#),
            ("sent/id.json", "[]"),
        ] {
            let scratch = Fixture::new();
            let path = scratch.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, value).unwrap();
            assert_eq!(fs::read_to_string(prepare(&scratch.0).unwrap().unwrap().join(name)).unwrap(), value);
        }
        let scratch = Fixture::new();
        let state = scratch.0.join("Library/Application Support/baaz");
        fs::create_dir_all(state.join("worktrees")).unwrap();
        assert!(prepare(&state).unwrap().unwrap().join("worktrees").is_dir());
        let custom = scratch.0.join("custom");
        fs::create_dir_all(custom.join("worktrees")).unwrap();
        assert_eq!(prepare(&custom).unwrap(), None);
    }

    #[test]
    fn archives_never_overwrite_an_earlier_generation() {
        let scratch = Fixture::new();
        fs::write(scratch.0.join("search.db"), b"first").unwrap();
        let first = prepare(&scratch.0).unwrap().unwrap();
        fs::write(scratch.0.join("search.db"), b"second").unwrap();
        let second = prepare(&scratch.0).unwrap().unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(first.join("search.db")).unwrap(), b"first");
        assert_eq!(fs::read(second.join("search.db")).unwrap(), b"second");
        assert_eq!(prepare(&scratch.0).unwrap(), None);
    }
}
