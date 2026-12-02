//! Muse's listing and index facts, kept in the `session` table (docs/85
//! 11.2): baaz.db is the one list source for every provider. Only for the
//! Muse sessions Baaz holds (docs/90 9.1): a row with a provider record or
//! the window's facts — made or adopted in this state — carries what its
//! `session/list` row said (`listing`, JSON, in the server's order) and
//! what Muse's index knows of it (`index_facts`, JSON; `created_by` as a
//! column: the made-by-another-client rule). A Muse session Baaz never held
//! has no row: baaz.db no longer mirrors Muse's whole store (4,651 rows,
//! 36 MB on a fresh state, F-005). `session-list-cache.json` and
//! `index-cache.json` are no longer written: their contents live here, and
//! the old files are imported once and removed.

use std::collections::HashMap;

use rusqlite::{params, Connection};

use crate::index::IndexEntry;
use crate::list_cache::{ListCache, ListedRow};

const PROVIDER: &str = "muse";

fn meta_set(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    super::exec(conn, "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)", params![key, value]).map(|_| ())
}

fn meta_get(conn: &Connection, key: &str) -> Option<String> {
    super::schema::meta(conn, key).ok().flatten()
}

/// The row of a Muse session Baaz holds (a record or the window's facts),
/// or — `all`, the one-time import of the old cache files, ahead of
/// [`adopt_shown`] — the row made when missing.
fn held_row(conn: &Connection, id: &str, all: bool) -> rusqlite::Result<Option<String>> {
    if all {
        return super::sessions::ensure_session(conn, PROVIDER, id, super::sessions::ORIGIN_LISTED).map(Some);
    }
    use rusqlite::OptionalExtension as _;
    conn.query_row(
        "SELECT id FROM session WHERE provider_session_id = ?1 AND provider_key IN (?2, '')
           AND (has_record = 1 OR has_meta = 1)
         ORDER BY provider_key = ?2 DESC LIMIT 1",
        params![id, PROVIDER],
        |row| row.get(0),
    )
    .optional()
}

/// Keep `listing` as the Muse list of the sessions Baaz holds: each held
/// row's listing, in the server's order; every other listed session is
/// skipped (docs/90 9.1), and a session no longer listed loses its listing.
/// One transaction.
pub fn save_listing(conn: &mut Connection, listing: &ListCache<ListedRow>) -> rusqlite::Result<()> {
    save_listing_rows(conn, listing, false)
}

/// [`save_listing`], or with `all` every listed row (the old files' import
/// ahead of [`adopt_shown`]; the perf store's 2,600-row fixture).
pub fn save_listing_rows(conn: &mut Connection, listing: &ListCache<ListedRow>, all: bool) -> rusqlite::Result<()> {
    super::check_writer("save listing");
    let tx = conn.transaction()?;
    super::exec(&tx, "UPDATE session SET listing = NULL, listing_order = NULL WHERE listing IS NOT NULL", [])?;
    for (order, row) in listing.sessions.iter().enumerate() {
        let Some(uuid) = held_row(&tx, &row.session_id, all)? else { continue };
        let json = serde_json::to_string(row).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        super::exec(&tx, "UPDATE session SET listing = ?1, listing_order = ?2 WHERE id = ?3", params![json, order as i64, uuid])?;
    }
    meta_set(&tx, "listing_source", &listing.source)?;
    meta_set(&tx, "listing_full_at", &listing.full_at_ms.to_string())?;
    meta_set(&tx, "listing_version", &listing.version.to_string())?;
    tx.commit()
}

/// The kept Muse list, `None` when none was ever kept (or by another
/// version).
pub fn load_listing(conn: &Connection) -> rusqlite::Result<Option<ListCache<ListedRow>>> {
    super::check_writer("load listing");
    let Some(version) = meta_get(conn, "listing_version").and_then(|v| v.parse::<u32>().ok()) else { return Ok(None) };
    if version != crate::list_cache::VERSION {
        return Ok(None);
    }
    let mut statement = conn.prepare_cached("SELECT listing FROM session WHERE listing IS NOT NULL ORDER BY listing_order")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut sessions = Vec::new();
    for json in rows {
        if let Ok(row) = serde_json::from_str::<ListedRow>(&json?) {
            sessions.push(row);
        }
    }
    Ok(Some(ListCache {
        version,
        source: meta_get(conn, "listing_source").unwrap_or_default(),
        full_at_ms: meta_get(conn, "listing_full_at").and_then(|v| v.parse().ok()).unwrap_or(0),
        sessions,
    }))
}

/// Keep `index` as Muse's index facts of the sessions Baaz holds: each
/// held session's entry, `created_by` beside it; every other session is
/// skipped (docs/90 9.1), and a session no longer in the index loses its
/// facts. One transaction.
pub fn save_index(conn: &mut Connection, index: &HashMap<String, IndexEntry>) -> rusqlite::Result<()> {
    save_index_rows(conn, index, false)
}

/// [`save_index`], or with `all` every indexed session (the old files'
/// import ahead of [`adopt_shown`]; the perf store's 2,600-row fixture).
pub fn save_index_rows(conn: &mut Connection, index: &HashMap<String, IndexEntry>, all: bool) -> rusqlite::Result<()> {
    super::check_writer("save index");
    let tx = conn.transaction()?;
    super::exec(&tx, "UPDATE session SET index_facts = NULL WHERE index_facts IS NOT NULL", [])?;
    for (id, entry) in index {
        let Some(uuid) = held_row(&tx, id, all)? else { continue };
        let mut kept = entry.clone();
        kept.search_text.clear();
        let json = serde_json::to_string(&kept).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        super::exec(&tx, "UPDATE session SET index_facts = ?1, created_by = ?2 WHERE id = ?3", params![json, entry.created_by, uuid])?;
    }
    meta_set(&tx, "index_kept", "1")?;
    tx.commit()
}

/// The kept index facts, keyed by session id (empty when none were kept).
pub fn load_index(conn: &Connection) -> rusqlite::Result<HashMap<String, IndexEntry>> {
    super::check_writer("load index");
    let mut statement = conn.prepare_cached("SELECT provider_session_id, index_facts FROM session WHERE index_facts IS NOT NULL")?;
    let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    let mut out = HashMap::new();
    for row in rows {
        let (id, json) = row?;
        if let Ok(entry) = serde_json::from_str::<IndexEntry>(&json) {
            out.insert(id, entry);
        }
    }
    Ok(out)
}

/// The kept Muse list (`None` when none was kept) and the index facts.
pub type ListAndIndex = (Option<ListCache<ListedRow>>, HashMap<String, IndexEntry>);

/// What a boot paints the sidebar from, in one query over the session table
/// (docs/85 11.2): the kept Muse list (`None` when none was kept) and the
/// index facts.
pub fn load_both(conn: &Connection) -> rusqlite::Result<ListAndIndex> {
    super::check_writer("load list and index");
    let version = meta_get(conn, "listing_version").and_then(|v| v.parse::<u32>().ok());
    let mut statement = conn.prepare_cached(
        "SELECT provider_session_id, listing, index_facts FROM session
         WHERE listing IS NOT NULL OR index_facts IS NOT NULL
         ORDER BY listing IS NULL, listing_order",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?))
    })?;
    let mut sessions = Vec::new();
    let mut index = HashMap::new();
    for row in rows {
        let (id, listing, facts) = row?;
        if let Some(row) = listing.and_then(|json| serde_json::from_str::<ListedRow>(&json).ok()) {
            sessions.push(row);
        }
        if let Some(entry) = facts.and_then(|json| serde_json::from_str::<IndexEntry>(&json).ok()) {
            index.insert(id, entry);
        }
    }
    let listing = (version == Some(crate::list_cache::VERSION)).then(|| ListCache {
        version: crate::list_cache::VERSION,
        source: meta_get(conn, "listing_source").unwrap_or_default(),
        full_at_ms: meta_get(conn, "listing_full_at").and_then(|v| v.parse().ok()).unwrap_or(0),
        sessions,
    });
    Ok((listing, index))
}

/// The one-time import of the old cache files next to the database (they
/// were caches: imported here, then removed).
pub(crate) fn import_old_files(conn: &mut Connection, state_dir: &std::path::Path) -> rusqlite::Result<()> {
    let list_file = state_dir.join("session-list-cache.json");
    // Every row, as the old files held them: the upgrade adoption that
    // runs next ([`adopt_shown`]) decides which the sidebar showed.
    if let Some(listing) = crate::list_cache::load::<ListedRow>(&list_file) {
        save_listing_rows(conn, &listing, true)?;
    }
    let index_file = state_dir.join("index-cache.json");
    let index = crate::index::load_cache(&index_file);
    if !index.is_empty() {
        save_index_rows(conn, &index, true)?;
    }
    let _ = std::fs::remove_file(list_file);
    let _ = std::fs::remove_file(index_file);
    Ok(())
}

/// One listed row [`adopt_shown`] weighs: its uuid, provider key, session
/// id, listing and index facts.
type Candidate = (String, String, String, Option<String>, Option<String>);

/// The `meta` key [`adopt_shown`] stamps when it has run.
pub const ADOPTED_KEY: &str = "muse_shown_adopted";

/// The one-time upgrade adoption (docs/90 9.1, review P0-5): every Muse
/// session the old rule showed — kept in this file's listing or index
/// facts, not a title side session, not made by another client unless the
/// person adopted it here — gets a provider record, so the rule that now
/// asks for one ([`crate::sidebar::held_here`]) hides none of the owner's
/// sessions. Then the mirror of Muse's store goes: a listed row Baaz holds
/// no view of loses its listing and index facts, and is deleted when
/// nothing hangs off it (no turn, attachment or worktree).
///
/// Runs once per file ([`ADOPTED_KEY`]), in one transaction: a wiped state
/// has nothing kept, so it adopts nothing, and a second launch adopts
/// nothing again. Returns how many sessions it adopted.
pub fn adopt_shown(conn: &mut Connection) -> rusqlite::Result<usize> {
    super::check_writer("adopt shown listed sessions");
    if meta_get(conn, ADOPTED_KEY).is_some() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let candidates: Vec<Candidate> = {
        let mut statement = tx.prepare(
            "SELECT id, provider_key, provider_session_id, listing, index_facts FROM session
             WHERE provider_key IN ('muse', '') AND has_record = 0
               AND (listing IS NOT NULL OR index_facts IS NOT NULL)",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut adopted = 0usize;
    for (uuid, key, id, listing, facts) in candidates {
        let listed = listing.and_then(|json| serde_json::from_str::<ListedRow>(&json).ok());
        let index = facts.and_then(|json| serde_json::from_str::<IndexEntry>(&json).ok());
        let meta = super::sessions::read_meta(&tx, &uuid)?;
        if !shown_by_the_old_rule(listed.as_ref(), index.as_ref(), meta.as_ref()) {
            continue;
        }
        // An unattributed row becomes Muse's, unless Muse already has one
        // for this id (that row is a candidate of its own).
        if key.is_empty() {
            if super::sessions::exact_row(&tx, PROVIDER, &id)?.is_some() {
                continue;
            }
            super::exec(&tx, "UPDATE session SET provider_key = ?1 WHERE id = ?2", params![PROVIDER, uuid])?;
        }
        let workspace = listed
            .as_ref()
            .and_then(|l| l.workspace_root.clone())
            .or_else(|| index.as_ref().and_then(|i| i.workspace_root.clone()));
        let ms = |text: Option<&str>| {
            text.and_then(|t| chrono::DateTime::parse_from_rfc3339(t.trim()).ok()).map(|at| at.timestamp_millis())
        };
        let index_ms = index.as_ref().and_then(|i| i.updated_at_us).map(|us| us / 1000);
        let created = ms(listed.as_ref().map(|l| l.created_at.as_str())).or(index_ms).unwrap_or(0);
        let updated = ms(listed.as_ref().and_then(|l| l.last_activity_at.as_deref()))
            .or(index_ms)
            .unwrap_or(created);
        let record = crate::provider_sessions::ProviderSessionRecord {
            provider: PROVIDER.to_owned(),
            session_id: id,
            workspace,
            created_ms: created,
            updated_ms: updated,
            turns: listed.as_ref().map(|l| l.turn_count).unwrap_or(0),
            origin: None,
        };
        super::sessions::write_record(&tx, &uuid, Some(&record))?;
        adopted += 1;
    }
    super::exec(
        &tx,
        "UPDATE session SET listing = NULL, listing_order = NULL, index_facts = NULL, created_by = NULL
         WHERE has_record = 0 AND has_meta = 0 AND (listing IS NOT NULL OR index_facts IS NOT NULL)",
        [],
    )?;
    super::exec(
        &tx,
        "DELETE FROM session
         WHERE has_record = 0 AND has_meta = 0 AND origin = ?1 AND worktree_id IS NULL
           AND NOT EXISTS (SELECT 1 FROM turn WHERE turn.session_id = session.id)
           AND NOT EXISTS (SELECT 1 FROM attachment WHERE attachment.session_id = session.id)",
        params![super::sessions::ORIGIN_LISTED],
    )?;
    meta_set(&tx, ADOPTED_KEY, &adopted.to_string())?;
    tx.commit()?;
    if adopted > 0 {
        crate::baaz_log!("db: adopted {adopted} Muse sessions the sidebar showed before docs/90 9.1");
    }
    Ok(adopted)
}

/// Whether the sidebar before docs/90 9.1 showed this Muse session: not a
/// title side session (its prompt prefix or side workspace, or the
/// window's own side flag), and not made by another client or in a temp
/// folder unless the person adopted it here
/// ([`crate::sidebar::made_by_another_client`]).
pub fn shown_by_the_old_rule(
    listed: Option<&ListedRow>,
    index: Option<&IndexEntry>,
    meta: Option<&crate::sessions::SessionMeta>,
) -> bool {
    let prompt = listed
        .and_then(|l| l.first_user_prompt.as_deref())
        .or_else(|| index.and_then(|i| i.first_user_prompt.as_deref()));
    let root = listed
        .and_then(|l| l.workspace_root.as_deref())
        .or_else(|| index.and_then(|i| i.workspace_root.as_deref()));
    !(meta.is_some_and(|m| m.side_session)
        || crate::titles::looks_like_side_session(prompt, root)
        || crate::sidebar::made_by_another_client(index, root, meta))
}
