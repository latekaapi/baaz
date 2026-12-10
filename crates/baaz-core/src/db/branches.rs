//! The `branch` table: which session is a branch of which,
//! and the user message it started at — what nests a branch under its
//! source in the sidebar and counts "2 branches" under the message.
//!
//! Keyed by session id: `branch.session` (the branch) and `branch.source`.

use rusqlite::{params, Connection};

/// Record `session` as a branch of `source` at `message`.
pub fn record(conn: &Connection, session: &str, source: &str, message: &str, at: i64) -> rusqlite::Result<()> {
    super::check_writer("record branch");
    conn.execute(
        "INSERT INTO branch(session, source, message, created_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(session) DO UPDATE SET source = ?2, message = ?3",
        params![session, source, message, at],
    )?;
    Ok(())
}

/// Keep the fork `session` opened as (A-018): the provider's own record of a
/// branch can wait for its first turn (Claude Code writes the fork's
/// transcript only then), and a reopen before it opens as this fork again.
pub fn keep_fork(conn: &Connection, session: &str, fork: &provider::ForkSource) -> rusqlite::Result<()> {
    super::check_writer("keep a branch's fork");
    let note = serde_json::json!({"source": fork.source, "throughTurn": fork.through_turn, "workspace": fork.workspace});
    conn.execute("UPDATE branch SET fork = ?2 WHERE session = ?1", params![session, note.to_string()])?;
    Ok(())
}

/// The fork `session` opened as, when it is a branch that kept one.
pub fn fork_of(conn: &Connection, session: &str) -> rusqlite::Result<Option<provider::ForkSource>> {
    use rusqlite::OptionalExtension as _;
    let note: Option<Option<String>> =
        conn.query_row("SELECT fork FROM branch WHERE session = ?1", params![session], |row| row.get(0)).optional()?;
    Ok(note.flatten().and_then(|note| {
        let note: serde_json::Value = serde_json::from_str(&note).ok()?;
        let text = |key: &str| note.get(key).and_then(serde_json::Value::as_str).map(str::to_owned);
        Some(provider::ForkSource { source: text("source")?, through_turn: text("throughTurn"), workspace: text("workspace") })
    }))
}

/// Every branch as `(branch, source)`.
pub fn all(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare("SELECT session, source FROM branch ORDER BY created_at")?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

/// The session `session` was branched from, when it is a branch.
pub fn source_of(conn: &Connection, session: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension as _;
    conn.query_row("SELECT source FROM branch WHERE session = ?1", params![session], |row| row.get(0)).optional()
}

/// How many branches start at each of `source`'s messages.
pub fn counts(conn: &Connection, source: &str) -> rusqlite::Result<Vec<(String, u32)>> {
    let mut stmt = conn.prepare("SELECT message, COUNT(*) FROM branch WHERE source = ?1 GROUP BY message")?;
    let rows = stmt.query_map(params![source], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branches_record_and_count_per_message() {
        let conn = crate::db::open_memory();
        record(&conn, "b1", "s", "u-1", 1).unwrap();
        record(&conn, "b2", "s", "u-1", 2).unwrap();
        record(&conn, "b3", "s", "u-4", 3).unwrap();
        record(&conn, "b4", "other", "u-1", 4).unwrap();
        let mut c = counts(&conn, "s").unwrap();
        c.sort();
        assert_eq!(c, vec![("u-1".to_owned(), 2), ("u-4".to_owned(), 1)]);
        assert_eq!(all(&conn).unwrap().len(), 4);
        assert_eq!(source_of(&conn, "b4").unwrap().as_deref(), Some("other"));
        assert_eq!(source_of(&conn, "s").unwrap(), None);
    }
}
