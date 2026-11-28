//! The `opened` table (owner 2026-11-28): which session an agent opened
//! with `session_new`, and the session whose agent opened it — what nests
//! the new session under its opener in the sidebar, across restarts.
//!
//! Keyed by session id: `opened.session` (the new one) and `opened.opener`.

use rusqlite::{params, Connection};

/// Version 10's table.
pub(crate) const V10: &str = "
CREATE TABLE IF NOT EXISTS opened(
    session TEXT PRIMARY KEY,
    opener TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
";

/// Record that `opener`'s agent opened `session`.
pub fn record(conn: &Connection, session: &str, opener: &str, at: i64) -> rusqlite::Result<()> {
    super::check_writer("record opened");
    conn.execute(
        "INSERT INTO opened(session, opener, created_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(session) DO UPDATE SET opener = ?2",
        params![session, opener, at],
    )?;
    Ok(())
}

/// Every opened session as `(session, opener)`, oldest first.
pub fn all(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare("SELECT session, opener FROM opened ORDER BY created_at")?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opened_sessions_record_once_each() {
        let conn = crate::db::open_memory();
        record(&conn, "n1", "lead", 1).unwrap();
        record(&conn, "n2", "lead", 2).unwrap();
        record(&conn, "n1", "other", 3).unwrap();
        assert_eq!(all(&conn).unwrap(), vec![("n1".to_owned(), "other".to_owned()), ("n2".to_owned(), "lead".to_owned())]);
    }
}
