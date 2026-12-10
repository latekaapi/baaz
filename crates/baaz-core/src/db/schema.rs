//! Database initialization and schema version checks.

use rusqlite::{params, Connection};

/// The schema written by this build.
pub const VERSION: i32 = 16;

/// 15 → 16 (A-018): a branch keeps the fork it opened as, so a reopen
/// before its first turn can open as that fork again.
const BRANCH_FORK: &str = "ALTER TABLE branch ADD COLUMN fork TEXT;";

/// The whole update from `version` to [`VERSION`], one transaction.
fn update_from(version: i32) -> Option<&'static str> {
    match version {
        14 => Some("CREATE TABLE acp_agent(
                        id TEXT PRIMARY KEY,
                        position INTEGER NOT NULL UNIQUE,
                        config TEXT NOT NULL
                    );
                    ALTER TABLE session ADD COLUMN acp_agent_id TEXT;
                    ALTER TABLE branch ADD COLUMN fork TEXT;"),
        15 => Some(BRANCH_FORK),
        _ => None,
    }
}

pub(crate) fn supports(version: i32) -> bool {
    version == VERSION || update_from(version).is_some()
}

/// Open the session schema, preserving rows on supported upgrades.
pub fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    super::check_writer("initialize schema");
    initialize(conn, VERSION, include_str!("baaz.sql"), update_from)
}

/// Create the complete schema, or run a supported update after taking a backup.
/// Unknown versions stay intact.
pub(crate) fn initialize(
    conn: &mut Connection, expected: i32, schema: &str, update_from: fn(i32) -> Option<&'static str>,
) -> rusqlite::Result<()> {
    let version = |conn: &Connection| conn.pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0));
    let stored = version(conn)?;
    if stored == expected {
        return Ok(());
    }
    let empty: bool = stored == 0 && conn.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |row| row.get::<_, bool>(0))?;
    let sql = if empty {
        schema
    } else {
        if version(conn)? == expected { return Ok(()); }
        let sql = update_from(stored).ok_or_else(|| rusqlite::Error::InvalidParameterName(
            format!("unsupported schema version {stored} (expected {expected})")
        ))?;
        if let Some(path) = conn.path().filter(|s| !s.is_empty()).map(std::path::Path::new) {
            super::integrity::before_migration(conn, path, stored, super::integrity::free_bytes(path))
                .map_err(rusqlite::Error::InvalidParameterName)?;
        }
        sql
    };
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let locked_version = version(&tx)?;
    if locked_version == expected {
        return tx.commit();
    }
    if locked_version != stored {
        return Err(rusqlite::Error::InvalidParameterName(format!("schema version changed to {locked_version} while opening")));
    }
    tx.execute_batch(sql)?;
    tx.pragma_update(None, "user_version", expected)?;
    tx.commit()
}

/// A `meta` value.
pub fn meta(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension as _;
    conn.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |row| row.get(0)).optional()
}
