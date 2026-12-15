//! Database initialization and schema version checks.

use rusqlite::{params, Connection};

/// The schema written by this build.
pub const VERSION: i32 = 18;

/// 14 → 15: the configured ACP agents, and which one a session uses.
macro_rules! acp_agents {
    () => {
        "CREATE TABLE acp_agent(
            id TEXT PRIMARY KEY,
            position INTEGER NOT NULL UNIQUE,
            config TEXT NOT NULL
        );
        ALTER TABLE session ADD COLUMN acp_agent_id TEXT;"
    };
}

/// 15 → 16 (A-018): a branch keeps the fork it opened as, so a reopen
/// before its first turn can open as that fork again.
macro_rules! branch_fork {
    () => {
        "ALTER TABLE branch ADD COLUMN fork TEXT;"
    };
}

/// 16 → 17 (docs/93, plan 95 8.3): the owner's added Claude accounts, and
/// which one a session runs on (`NULL`: the default account, so every
/// session that existed before keeps running as it did).
macro_rules! claude_accounts {
    () => {
        "CREATE TABLE claude_account(
            id TEXT PRIMARY KEY,
            position INTEGER NOT NULL UNIQUE,
            name TEXT NOT NULL,
            colour TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        ALTER TABLE session ADD COLUMN account_id TEXT;"
    };
}

/// Clear only the derived cache. The first refresh rebuilds all dates
/// from the ledger, including compactions and missing prices.
macro_rules! usage_prices {
    () => {
        "ALTER TABLE usage_daily ADD COLUMN unpriced_turns INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE usage_daily ADD COLUMN missing_costs INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE usage_daily ADD COLUMN legacy_unpriced INTEGER NOT NULL DEFAULT 0;
        DELETE FROM usage_daily;"
    };
}

/// Recreate the earlier shape in upgrade fixtures built from today's schema.
#[cfg(test)]
pub(crate) fn before_usage_prices(conn: &Connection) {
    conn.execute_batch(
        "ALTER TABLE usage_daily DROP COLUMN unpriced_turns;
         ALTER TABLE usage_daily DROP COLUMN missing_costs;
         ALTER TABLE usage_daily DROP COLUMN legacy_unpriced;",
    ).unwrap();
}

/// The whole update from `version` to [`VERSION`], one transaction: every
/// step after `version`, in order.
fn update_from(version: i32) -> Option<&'static str> {
    match version {
        14 => Some(concat!(acp_agents!(), branch_fork!(), claude_accounts!(), usage_prices!())),
        15 => Some(concat!(branch_fork!(), claude_accounts!(), usage_prices!())),
        16 => Some(concat!(claude_accounts!(), usage_prices!())),
        17 => Some(usage_prices!()),
        _ => None,
    }
}

pub(crate) fn supports(version: i32) -> bool {
    version == VERSION || update_from(version).is_some()
}

/// Open the session schema, preserving rows on supported upgrades.
pub fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    super::check_writer("initialize schema");
    initialize(conn, VERSION, include_str!("baaz.sql"), update_from)?;
    super::sessions::repair_agent_bindings(conn)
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
