//! The import journal records which sessions each import added.

use rusqlite::{params, Connection};

use crate::import::{Journal, JournalRun, JournalSession};

/// The import journal: every run not undone, oldest first.
pub fn read_import(conn: &Connection) -> rusqlite::Result<Journal> {
    super::check_writer("read import journal");
    let mut runs: Vec<JournalRun> = conn
        .prepare_cached("SELECT id, started_at FROM import_job ORDER BY started_at, rowid")?
        .query_map([], |row| Ok(JournalRun { id: row.get(0)?, at_ms: row.get(1)?, sessions: Vec::new() }))?
        .collect::<rusqlite::Result<_>>()?;
    let mut items = conn.prepare_cached(
        "SELECT provider_key, provider_session_id FROM import_item WHERE job_id = ?1 ORDER BY ordinal",
    )?;
    for run in &mut runs {
        run.sessions = items
            .query_map(params![run.id], |row| Ok(JournalSession { provider: row.get(0)?, session_id: row.get(1)? }))?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(Journal { runs })
}

/// Replace the import journal with `journal`, in one transaction.
pub fn write_import(conn: &mut Connection, journal: &Journal) -> rusqlite::Result<()> {
    super::check_writer("write import journal");
    let tx = conn.transaction()?;
    put_import(&tx, journal)?;
    tx.commit()
}

/// [`write_import`] inside a caller's transaction (the importer's).
pub(crate) fn put_import(conn: &Connection, journal: &Journal) -> rusqlite::Result<()> {
    super::exec(conn, "DELETE FROM import_item", [])?;
    super::exec(conn, "DELETE FROM import_job", [])?;
    for run in &journal.runs {
        super::exec(conn, 
            "INSERT OR REPLACE INTO import_job(id, started_at) VALUES (?1, ?2)",
            params![run.id, run.at_ms],
        )?;
        for (ordinal, session) in run.sessions.iter().enumerate() {
            super::exec(conn, 
                "INSERT OR REPLACE INTO import_item(job_id, ordinal, provider_key, provider_session_id)
                 VALUES (?1, ?2, ?3, ?4)",
                params![run.id, ordinal as i64, session.provider, session.session_id],
            )?;
        }
    }
    Ok(())
}
