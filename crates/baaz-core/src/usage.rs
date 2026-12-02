//! Usage history: one row per finished turn, keyed on the turn (Task D1).
//!
//! Baaz records no transcript of its own — the providers stay the system of
//! record — but beside them Baaz keeps a ledger: the `turn` rows of its own
//! `baaz.db` ([`crate::db::turns`]), next to `search.db` rather than inside
//! it. A search index is a rebuildable cache with its own schema churn; a
//! usage ledger must never be dropped by an unrelated migration, so the two
//! do not share a file (or a lock). Before `baaz.db` had its own schema
//! (docs/82 4.12) the ledger was a table of its own, `usage_turns`,
//! versioned in `meta.schema_version` (1–3); [`upgrade_legacy_ledger`]
//! still brings such a file to version 3 so the database's first step can
//! copy it into `turn`, and leaves the old table in place.
//!
//! One row per finished turn:
//!
//! * The key is `(session_id, turn_id)`. An earlier schema keyed on
//!   `(session_id, view_cursor)` — the cursor of the turn's terminal event.
//!   That was wrong: the live path stamps a whole batch of finished turns
//!   with one cursor while the backfill path stamps each turn with its own
//!   event's cursor, so one turn recorded through both paths landed twice
//!   under two cursors (seen in a real database: 16 rows, 16 cursors,
//!   15 turns). Keying on the turn makes the two paths agree regardless of
//!   which cursor each chose: replaying the same turn twice is a no-op,
//!   because every insert is `ON CONFLICT DO NOTHING`. That is what makes
//!   the live write and the backfill safe to overlap — a session recorded
//!   live and then paged in again gains nothing twice.
//! * `view_cursor` is still stored on every row — it says where the turn sat
//!   in the view — but it is an ordinary data column now, not the key.
//! * `cache_read_tokens` / `cache_write_tokens` are `NULL` when the provider
//!   never said — not zero. `None` in [`aui_protocol::TurnMeta`] stays `NULL`
//!   in the row; a later sum may `COALESCE` them, but the write must not.
//!   The same for the cost: `NULL` with `cost_source = 'unknown'` when the
//!   provider never reports one (D-7).
//!
//! Every write is fire-and-forget: [`record_backfilled`] queues the rows on
//! `baaz.db`'s writer, which lands them in one transaction and swallows every
//! failure with a one-line log. A locked database, a missing directory and a
//! schema this build has never seen are all ordinary, and none of them may
//! ever be visible to the person. Usage history is a ledger, not a feature
//! anything blocks on.

use std::path::PathBuf;

use aui_protocol::TurnMeta;
use rusqlite::{params, Connection};

/// `~/Library/Application Support/baaz/baaz.db` — a new file beside
/// `search.db`, not a table inside it (see the module docs for why).
pub fn db_path() -> PathBuf {
    crate::db::path()
}

/// The ledger schema version, stamped in `meta`.
///
/// Version 1 keyed `usage_turns` on `(session_id, view_cursor)`; version 2
/// re-keys it on `(session_id, turn_id)` (Task D1); version 3 adds the
/// `provider` tag (W5: which lane served the turn — `"muse"`,
/// `"claude-code"`, `"codex"`, or `""` for rows written before the tag
/// existed). A version-1 database is migrated in place (see
/// [`migrate_v1_to_v2`]): no history is dropped —
/// rows already there are carried over, except that a turn stored twice
/// under two cursors collapses to one row (the copy with real token data
/// wins, then the later write; see [`COPY_V1_TO_V2`]). The
/// migration is all-or-nothing — rename, rebuild, copy, drop and the version
/// stamp run inside a single transaction — and a `usage_turns_v1` left over
/// from an interrupted attempt is finished on the next open rather than
/// erroring (rows already in the live table win; the backup only fills gaps).
/// The version-2 to version-3 step adds the tag column with a default in
/// its own single transaction (see [`migrate_v2_to_v3`]), so the key never
/// changes and no row is rewritten.
/// A missing or unparseable stamp is never taken for a fresh install while a
/// ledger exists: the table's real primary key decides (v1 migrates, v2
/// gains the tag column and is re-stamped, anything else fails loudly). A
/// database stamped with a version this build has never seen is left alone
/// and every write is skipped (with a log line) until a build that knows
/// that version arrives.
const SCHEMA_VERSION: u32 = 3;

/// One finished turn, ready to record.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageRow {
    /// The Muse session the turn ran in.
    pub session_id: String,
    /// Where the turn sat in the view — an ordinary data column, not the
    /// key. The live path and the backfill path legitimately disagree about
    /// this for one turn, which is why it must not key the row.
    pub view_cursor: String,
    /// The turn that finished — half of the primary key.
    pub turn_id: String,
    /// When Baaz recorded the row, as Unix milliseconds.
    pub finished_at_ms: i64,
    /// Model that produced the turn.
    pub model: String,
    /// Wall-clock time for the turn, in milliseconds.
    pub duration_ms: i64,
    /// Prompt tokens billed.
    pub tokens_in: i64,
    /// Completion tokens billed.
    pub tokens_out: i64,
    /// Reasoning tokens billed.
    pub reasoning_tokens: i64,
    /// Cache read tokens, or `None` when the provider never told us.
    pub cache_read_tokens: Option<i64>,
    /// Cache write tokens, or `None` when the provider never told us.
    pub cache_write_tokens: Option<i64>,
    /// Provider-reported cache tokens.
    pub cached_tokens: i64,
    /// Cost of the turn in US dollars.
    pub cost_usd: f64,
    /// Which lane served the turn: `"muse"`, `"claude-code"` or `"codex"`.
    /// `""` on rows written before the tag existed (schema version 2 and
    /// earlier) — never `NULL`, so the column needs no null handling.
    pub provider: String,
    /// A compaction, not a person's turn (docs/85 10.4): written with
    /// `role = 'compaction'`, so the ledger counts its cost and every
    /// per-turn reader (`role = 'assistant'`) leaves it out.
    pub compaction: bool,
    /// How the login that ran the turn pays (docs/90 9.5):
    /// [`provider::BillingMode::as_str`], `""` when not known (rows from
    /// before the column). Only `perToken` makes a cost "billed"; a
    /// subscription's reported cost is an estimate at API prices.
    pub billing: String,
}

/// Build the row a finished turn writes: the fold's final [`TurnMeta`] for
/// `turn_id`, carrying the `view_cursor` the writing path saw.
///
/// The `Option` cache counters pass through untouched — `None` stays `NULL`,
/// never zero — and the token counts are stored as-is: the cache counters
/// are not summable into `tokens_in` under every provider's convention.
/// The cursor is data, not identity: the row is keyed on
/// `(session_id, turn_id)`, so the same turn built with two different
/// cursors still writes one row.
pub fn row_from_finished(
    session_id: &str,
    view_cursor: &str,
    turn_id: &str,
    finished_at_ms: i64,
    meta: &TurnMeta,
) -> UsageRow {
    UsageRow {
        session_id: session_id.to_owned(),
        view_cursor: view_cursor.to_owned(),
        turn_id: turn_id.to_owned(),
        finished_at_ms,
        model: meta.model.clone(),
        duration_ms: meta.duration_ms as i64,
        tokens_in: meta.tokens_in as i64,
        tokens_out: meta.tokens_out as i64,
        reasoning_tokens: meta.reasoning_tokens as i64,
        cache_read_tokens: meta.cache_read_tokens.map(|v| v as i64),
        cache_write_tokens: meta.cache_write_tokens.map(|v| v as i64),
        cached_tokens: meta.cached_tokens as i64,
        cost_usd: meta.cost_usd,
        provider: String::new(),
        compaction: false,
        billing: String::new(),
    }
}

impl UsageRow {
    /// Tag the row with the lane that served it. The muse lane never calls
    /// this — its rows keep today's untagged shape — while the provider
    /// lane tags every row it writes.
    pub fn with_provider(mut self, provider: &str) -> Self {
        self.provider = provider.to_owned();
        self
    }

    /// Say how the login that ran the turn pays (docs/90 9.5).
    pub fn with_billing(mut self, billing: provider::BillingMode) -> Self {
        self.billing = billing.as_str().to_owned();
        self
    }

    /// Mark the row a compaction (docs/85 10.4).
    pub fn as_compaction(mut self) -> Self {
        self.compaction = true;
        self
    }
}

/// This moment as Unix milliseconds, for [`UsageRow::finished_at_ms`].
///
/// Backfilled rows carry the time they were recorded, not the time the turn
/// ran: a `view/page` carries the turn's duration but no wall-clock for its
/// terminal, so the recording time is the honest stamp.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Open `baaz.db` at `path` on the calling thread, as the writer would
/// ([`crate::db::open_at`]): what this module's tests read the ledger
/// through (`:memory:` included).
#[cfg(any(test, feature = "test-support"))]
pub fn open_at(path: &std::path::Path) -> Result<Connection, rusqlite::Error> {
    crate::db::as_writer(|| crate::db::open_at(path))
}

/// Bring the ledger that predates `baaz.db`'s own schema (`usage_turns`,
/// versioned in `meta.schema_version`) to its version 3, so
/// [`crate::db::schema`] can copy its rows into `turn`. `Ok(false)`: there
/// is no such ledger (a fresh file). An error leaves the file as found: a
/// ledger stamped by a build newer than any that wrote one, or of a shape
/// nothing recognises.
pub fn upgrade_legacy_ledger(connection: &mut Connection) -> Result<bool, rusqlite::Error> {
    let meta_exists = table_exists(connection, "meta")?;
    let stored_raw: Option<String> = if meta_exists {
        connection
            .query_row("SELECT value FROM meta WHERE key = 'schema_version'", [], |row| {
                row.get::<_, String>(0)
            })
            .ok()
    } else {
        None
    };
    if stored_raw.is_none()
        && !table_exists(connection, "usage_turns")?
        && !table_exists(connection, "usage_turns_v1")?
    {
        return Ok(false);
    }
    connection.execute_batch("CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);")?;
    let stored: Option<u32> = stored_raw
        .as_deref()
        .and_then(|value| value.parse().ok());
    match stored {
        Some(version) if version == SCHEMA_VERSION => {
            connection.execute_batch(LEDGER_DDL_V3)?;
            // A backup left beside a stamped v3 is merged back, never left
            // to sit beside the live table unread.
            drain_backup_table(connection)?;
        }
        Some(2) => {
            migrate_v2_to_v3(connection)?;
        }
        Some(1) => {
            migrate_v1_to_v2(connection)?;
            migrate_v2_to_v3(connection)?;
        }
        Some(0) | None => {
            // No readable stamp: the table's real shape decides — never
            // the assumption that this is a fresh ledger.
            open_unstamped(connection, stored_raw.as_deref())?;
        }
        Some(version) => {
            // A ledger this build has never seen: leave it alone.
            crate::baaz_log!(
                "usage ledger schema version {version} is newer than this build ({SCHEMA_VERSION}); it is left as it is"
            );
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "unsupported usage ledger schema version {version}"
            )));
        }
    }
    Ok(true)
}

/// Open a database whose `schema_version` is missing or does not parse.
///
/// An unreadable stamp on a file with no ledger is a fresh install. On a
/// file that already holds a `usage_turns` table it must never be taken for
/// one: stamping a version-1 table as version-2 is what once left the ledger
/// silently dead (every later `record_turn` failing on the untouched v1 key
/// while the file claimed health). So the table's real primary key decides:
/// a version-1 key migrates, a version-2 key is re-stamped, and anything
/// else fails loudly with the stamp untouched.
fn open_unstamped(
    connection: &mut Connection,
    stored_raw: Option<&str>,
) -> Result<(), rusqlite::Error> {
    if table_exists(connection, "usage_turns_v1")? {
        // A backup without a readable stamp: an interrupted migration is the
        // only thing that leaves one. Finish it.
        return migrate_v1_to_v2(connection);
    }
    match usage_turns_pk(connection)? {
        None => stamp_fresh_v3(connection),
        Some(pk) if is_v2_pk(&pk) => {
            // A version-2 key with no readable stamp: the tag column may or
            // may not be there yet (a kill between the v3 alter and its
            // stamp), so ensure it, then stamp — together, in one
            // transaction.
            connection.execute_batch(LEDGER_DDL_V3)?;
            let txn = connection.transaction()?;
            ensure_provider_column(&txn)?;
            txn.execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES ('schema_version', ?1)",
                params![SCHEMA_VERSION.to_string()],
            )?;
            txn.commit()?;
            Ok(())
        }
        Some(pk) if is_v1_pk(&pk) => {
            migrate_v1_to_v2(connection)?;
            migrate_v2_to_v3(connection)
        }
        Some(_) => Err(unreadable_version_error(stored_raw)),
    }
}

/// The loud failure for a stamp nobody can parse on a table of unknown
/// shape: the file is left exactly as found — in particular nothing is
/// stamped — so the next open fails the same way instead of going quietly
/// dark.
fn unreadable_version_error(stored_raw: Option<&str>) -> rusqlite::Error {
    let seen = stored_raw.unwrap_or("<missing>");
    crate::baaz_log!(
        "usage database schema_version {seen:?} is unreadable and usage_turns has an unknown shape; usage history is paused"
    );
    rusqlite::Error::InvalidParameterName(format!(
        "unreadable baaz.db schema_version {seen:?} on an unknown usage_turns shape"
    ))
}

/// Whether a table by that name exists.
fn table_exists(connection: &Connection, name: &str) -> Result<bool, rusqlite::Error> {
    let count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// The primary-key columns of `usage_turns`, in key order — `None` when the
/// table does not exist.
fn usage_turns_pk(connection: &Connection) -> Result<Option<Vec<String>>, rusqlite::Error> {
    if !table_exists(connection, "usage_turns")? {
        return Ok(None);
    }
    let mut statement =
        connection.prepare("SELECT name FROM pragma_table_info('usage_turns') WHERE pk > 0 ORDER BY pk")?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(columns))
}

/// The version-1 key: `(session_id, view_cursor)`.
fn is_v1_pk(pk: &[String]) -> bool {
    pk.iter().map(String::as_str).collect::<Vec<_>>() == ["session_id", "view_cursor"]
}

/// The version-2 key: `(session_id, turn_id)`.
fn is_v2_pk(pk: &[String]) -> bool {
    pk.iter().map(String::as_str).collect::<Vec<_>>() == ["session_id", "turn_id"]
}

/// Stamp a fresh (or backup-only) file as version 3, with the schema build
/// in the same transaction.
fn stamp_fresh_v3(connection: &mut Connection) -> Result<(), rusqlite::Error> {
    let txn = connection.transaction()?;
    txn.execute_batch(LEDGER_DDL_V3)?;
    txn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES ('schema_version', ?1)",
        params![SCHEMA_VERSION.to_string()],
    )?;
    txn.commit()?;
    Ok(())
}

/// Add the version-3 `provider` tag column when it is missing: a no-op on a
/// ledger that already has it, so an interrupted migration's rerun is safe.
fn ensure_provider_column(connection: &Connection) -> Result<(), rusqlite::Error> {
    let mut statement = connection.prepare("SELECT name FROM pragma_table_info('usage_turns')")?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if columns.iter().any(|column| column == "provider") {
        return Ok(());
    }
    connection.execute_batch("ALTER TABLE usage_turns ADD COLUMN provider TEXT NOT NULL DEFAULT '';")?;
    Ok(())
}

/// Tag a version-2 ledger as version 3: the tag column plus the version
/// stamp, inside a single transaction — the key never changes and no row
/// is rewritten, so an interruption leaves either the untouched version-2
/// database or the finished version-3 one.
fn migrate_v2_to_v3(connection: &mut Connection) -> Result<(), rusqlite::Error> {
    let txn = connection.transaction()?;
    ensure_provider_column(&txn)?;
    txn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES ('schema_version', ?1)",
        params![SCHEMA_VERSION.to_string()],
    )?;
    txn.commit()?;
    Ok(())
}

/// Merge a leftover `usage_turns_v1` back into a stamped version-3 ledger:
/// the live table wins key conflicts (the copy is `INSERT OR IGNORE` into
/// it), the backup only fills gaps, and then the backup is dropped — all in
/// one transaction. Nothing in either table is lost.
fn drain_backup_table(connection: &mut Connection) -> Result<(), rusqlite::Error> {
    if !table_exists(connection, "usage_turns_v1")? {
        return Ok(());
    }
    let txn = connection.transaction()?;
    txn.execute(COPY_V1_TO_V2, [])?;
    txn.execute_batch("DROP TABLE usage_turns_v1;")?;
    txn.commit()?;
    Ok(())
}

/// The version-3 ledger: one row per `(session_id, turn_id)`, with the view
/// cursor kept as an ordinary column and the serving lane in `provider`.
/// The key is unchanged from version 2, so the version-3 step adds the tag
/// column rather than rebuilding the table.
const LEDGER_DDL_V3: &str = "CREATE TABLE IF NOT EXISTS usage_turns(
    session_id TEXT NOT NULL,
    view_cursor TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    finished_at_ms INTEGER NOT NULL,
    model TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    tokens_in INTEGER NOT NULL,
    tokens_out INTEGER NOT NULL,
    reasoning_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER,
    cache_write_tokens INTEGER,
    cached_tokens INTEGER NOT NULL,
    cost_usd REAL NOT NULL,
    provider TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (session_id, turn_id)
 ) WITHOUT ROWID;
 CREATE INDEX IF NOT EXISTS usage_turns_finished_at ON usage_turns(finished_at_ms);";

/// The copy half of the migration: every row of the version-1 backup lands
/// in the version-2 table, and rows already in the live table keep their
/// seats (`INSERT OR IGNORE` into it). Idempotent: re-running it over an
/// already-copied backup changes nothing.
///
/// A turn the old key stored twice under two cursors cannot survive twice
/// under the new one, so it collapses to a single row. **Which copy
/// survives is decided here, and it is decided on the data, not on the
/// cursor.** `INSERT OR IGNORE` keeps whichever row arrives first, so the
/// `ORDER BY` states the preference, best first:
///
/// 1. **A row with non-zero `tokens_in` beats a zero one.** A zero-token
///    row is a write that never learned the real figure; the other copy is
///    strictly better data. In SQLite `tokens_in = 0` is 1 when true, so
///    ordering that column ascending puts the non-zero row first.
/// 2. **Then the later `finished_at_ms`.** If both copies carry real but
///    different figures, the later write saw more. This is chronology,
///    which is the thing the cursor is not.
/// 3. **Then `view_cursor`,** only so the result stays deterministic when
///    the first two cannot separate the rows. It decides nothing on its own.
///
/// This replaces an ordering on `view_cursor` alone, which was unsafe. The
/// cursor is an opaque, server-issued string: lexicographic order tracks
/// something meaningful only while both cursors share a digit width — `:9`
/// sorts *after* `:10` — and it is unrelated both to chronology and to
/// which write was live rather than backfill. On the owner's real database
/// it happened to pick correctly, keeping a 92,278-token row over a
/// 0-token one; had it gone the other way the ledger would have lost
/// 114,911 tokens instead of 22,633. That was luck, and luck is not a
/// tie-break. The four `tests` below pin both orientations of that pair.
const COPY_V1_TO_V2: &str = "INSERT OR IGNORE INTO usage_turns(
    session_id, view_cursor, turn_id, finished_at_ms, model, duration_ms,
    tokens_in, tokens_out, reasoning_tokens,
    cache_read_tokens, cache_write_tokens, cached_tokens, cost_usd
 ) SELECT
    session_id, view_cursor, turn_id, finished_at_ms, model, duration_ms,
    tokens_in, tokens_out, reasoning_tokens,
    cache_read_tokens, cache_write_tokens, cached_tokens, cost_usd
 FROM usage_turns_v1
 ORDER BY session_id, turn_id, (tokens_in = 0) ASC, finished_at_ms DESC, view_cursor ASC";

/// Re-key a version-1 ledger from `(session_id, view_cursor)` to
/// `(session_id, turn_id)`.
///
/// Nothing already there is dropped, with one deliberate exception: a turn
/// the old key stored twice under two cursors cannot survive twice under
/// the new one, so it collapses to a single row — the copy carrying real
/// token data wins, then the later write; see [`COPY_V1_TO_V2`] for why the
/// cursor no longer decides this. Every other row is carried over
/// byte-identical.
///
/// The whole swap — rename, rebuild, copy, drop — plus the version stamp
/// runs inside a single transaction, so an interruption at any statement
/// boundary leaves either the untouched version-1 database or the finished
/// version-2 one, never a half state. A `usage_turns_v1` left over from an
/// interrupted earlier attempt is finished rather than errored on: its rows
/// merge into the live table (which wins key conflicts, so no reachable row
/// is ever destroyed — the live rows of a half-migration are already copies
/// of the same backup data, or the table is still empty), the backup is
/// dropped, and the stamp lands in the same transaction.
fn migrate_v1_to_v2(connection: &mut Connection) -> Result<(), rusqlite::Error> {
    migrate_steps(connection, None)
}

/// Fail after the k-th migration statement instead of running the rest: the
/// test seam that simulates a kill between statements. Production always
/// passes `None`, which runs the migration to completion.
#[cfg(test)]
fn migrate_interrupted_after(
    connection: &mut Connection,
    after: u32,
) -> Result<(), rusqlite::Error> {
    migrate_steps(connection, Some(after))
}

/// The migration body shared by the real run and the interruption seam.
/// Statements are numbered 1–4 in the order the old code ran them —
/// rename, rebuild, copy, drop — so a test can stop after any one of them.
fn migrate_steps(
    connection: &mut Connection,
    interrupt_after: Option<u32>,
) -> Result<(), rusqlite::Error> {
    fn interrupted(after: Option<u32>, step: u32) -> Result<(), rusqlite::Error> {
        if after == Some(step) {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "simulated interruption after migration statement {step}"
            )));
        }
        Ok(())
    }
    if !table_exists(connection, "usage_turns_v1")? {
        // No half-migration in flight: look at the live table's shape.
        match usage_turns_pk(connection)? {
            None => {
                // Stamped 1 but the table never landed (a crash between the
                // stamp and the write, or a hand-made file): build the new
                // schema and stamp it, together.
                return stamp_fresh_v3(connection);
            }
            Some(pk) if is_v2_pk(&pk) => {
                // Already re-keyed with the stamp lost (a kill between the
                // old code's drop and its stamp): tag it and stamp it.
                return migrate_v2_to_v3(connection);
            }
            Some(_) => {
                // A version-1 key migrates below. Anything else reaches the
                // copy, which fails on unknown columns — loudly, and rolled
                // back to the untouched database.
            }
        }
    }
    // Whether the rename already happened decides which statements still
    // need running; everything below is one transaction either way.
    let renamed = table_exists(connection, "usage_turns_v1")?;
    let txn = connection.transaction()?;
    if !renamed {
        txn.execute_batch("ALTER TABLE usage_turns RENAME TO usage_turns_v1;")?;
        interrupted(interrupt_after, 1)?;
    }
    txn.execute_batch(LEDGER_DDL_V3)?;
    interrupted(interrupt_after, 2)?;
    txn.execute(COPY_V1_TO_V2, [])?;
    interrupted(interrupt_after, 3)?;
    txn.execute_batch("DROP TABLE usage_turns_v1;")?;
    interrupted(interrupt_after, 4)?;
    txn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES ('schema_version', ?1)",
        params![SCHEMA_VERSION.to_string()],
    )?;
    txn.commit()?;
    Ok(())
}

/// Record one finished turn in `baaz.db`'s `turn` table, under its
/// session's row ([`crate::db::turns::record_ledger_row`]).
///
/// `INSERT … ON CONFLICT DO NOTHING`: writing the same turn twice is a
/// no-op, not an error and not an update — the live path and the backfill
/// path may each record a turn under a different cursor, and the second
/// write changes nothing. Returns whether the row was new.
pub fn record_turn(connection: &Connection, row: &UsageRow) -> Result<bool, rusqlite::Error> {
    crate::db::turns::record_ledger_row(connection, row)
}

/// The row for (`session_id`, `turn_id`), or `None` when it was never
/// recorded. Best-effort: any failure yields `None`.
/// Test-only for now: nothing in the app reads the ledger yet.
#[cfg(any(test, feature = "test-support"))]
pub fn find_turn(connection: &Connection, session_id: &str, turn_id: &str) -> Option<UsageRow> {
    crate::db::turns::find_ledger(connection, session_id, turn_id)
}

/// How many turns `session_id` has recorded, or `0` when the database cannot
/// say. Best-effort, like [`find_turn`].
/// Test-only for now: nothing in the app reads the ledger yet.
#[cfg(any(test, feature = "test-support"))]
pub fn count_for_session(connection: &Connection, session_id: &str) -> usize {
    crate::db::turns::count_ledger(connection, session_id)
}

/// [`find_turn`] in this run's `baaz.db`, through its writer: what the
/// app's tests read the ledger back with.
#[cfg(any(test, feature = "test-support"))]
pub fn find_recorded(session_id: &str, turn_id: &str) -> Option<UsageRow> {
    let (session_id, turn_id) = (session_id.to_owned(), turn_id.to_owned());
    crate::db::read(crate::db::path(), move |db| find_turn(&db.conn, &session_id, &turn_id)).flatten()
}

/// [`count_for_session`] in this run's `baaz.db`, through its writer.
#[cfg(any(test, feature = "test-support"))]
pub fn count_recorded(session_id: &str) -> usize {
    let session_id = session_id.to_owned();
    crate::db::read(crate::db::path(), move |db| count_for_session(&db.conn, &session_id)).unwrap_or(0)
}

/// Record finished turns into the database at `path`, on its writer,
/// swallowing every failure with a log line: a locked database, a missing
/// directory and a schema this build has never seen are all ordinary, and
/// none of them may reach the person. The rows land in one transaction.
fn record_at(path: std::path::PathBuf, rows: Vec<UsageRow>) {
    crate::db::run(path, move |db| {
        if let Err(error) = crate::db::turns::record_ledger(&mut db.conn, &rows) {
            crate::baaz_log!("usage history write failed ({error}); turns not recorded");
        }
    });
}

/// Record finished turns — the live path and a backfilled page both come
/// through here, a live turn simply arriving as a one-element slice.
///
/// Fire-and-forget: rows whose turn is already recorded are no-ops, so
/// overlapping a live-recorded session is safe and cheap — even though the
/// two paths stamp different cursors on the same turn. That idempotence is
/// what the turn as primary key buys.
pub fn record_backfilled(rows: &[UsageRow]) {
    if rows.is_empty() {
        return;
    }
    record_at(db_path(), rows.to_vec());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory() -> Connection {
        open_at(std::path::Path::new(":memory:")).expect("in-memory usage db")
    }

    fn meta() -> TurnMeta {
        TurnMeta {
            model: "muse-spark".to_owned(),
            duration_ms: 12_400,
            tokens_in: 100,
            tokens_out: 50,
            reasoning_tokens: 7,
            cost_usd: 0.0,
            cache_read_tokens: Some(11),
            cache_write_tokens: Some(13),
            cached_tokens: 17,
        }
    }

    fn row(cursor: &str, turn: &str) -> UsageRow {
        row_from_finished("s-1", cursor, turn, 1_700_000_000_000, &meta())
    }

    #[test]
    fn a_finished_turn_writes_one_row_with_every_field() {
        let connection = memory();
        assert!(record_turn(&connection, &row("v:s:1", "t-1")).expect("record"));
        let read = find_turn(&connection, "s-1", "t-1").expect("row is there");
        assert_eq!(read, row("v:s:1", "t-1"));
        assert_eq!(read.model, "muse-spark");
        assert_eq!(read.duration_ms, 12_400);
        assert_eq!(read.tokens_in, 100);
        assert_eq!(read.tokens_out, 50);
        assert_eq!(read.reasoning_tokens, 7);
        assert_eq!(read.cache_read_tokens, Some(11));
        assert_eq!(read.cache_write_tokens, Some(13));
        assert_eq!(read.cached_tokens, 17);
        assert_eq!(count_for_session(&connection, "s-1"), 1);
    }

    /// The W5 ledger arm: each settled provider turn records one tagged
    /// row, and replaying it (a reopen replays the same finished turns)
    /// is a no-op — one row per turn, never two.
    #[test]
    fn a_provider_turn_writes_one_tagged_row_and_replays_do_not_double_count() {
        let connection = memory();
        let mut meta = meta();
        meta.cost_usd = 0.04;
        let live =
            row_from_finished("s-p", "v:s:9", "t-9", 1_700_000_000_000, &meta).with_provider("codex");
        assert!(record_turn(&connection, &live).expect("provider turn records"));
        let read = find_turn(&connection, "s-p", "t-9").expect("row is there");
        assert_eq!(read.provider, "codex");
        assert_eq!(read.cost_usd, 0.04, "the adapter-reported cost lands on the row");
        assert_eq!(read.tokens_in, 100);
        // The reopen replay of the same finished turn, stamped with a
        // different cursor: a no-op, not a second row.
        let replay =
            row_from_finished("s-p", "t-9", "t-9", 1_700_000_001_000, &meta).with_provider("codex");
        assert!(
            !record_turn(&connection, &replay).expect("replay records"),
            "a replayed turn changes nothing"
        );
        assert_eq!(count_for_session(&connection, "s-p"), 1, "one row per settled turn");
    }

    /// The W8 ledger arm: a multi-message Claude Code turn (`edit.jsonl`:
    /// Write, Edit, DONE) records exactly one row — keyed by the turn,
    /// never the message — and replaying the same session's history adds
    /// none. Folding one turn per message records three rows with the
    /// whole turn's totals copied into each.
    #[test]
    fn a_claude_code_turn_writes_one_row_and_history_replay_adds_none() {
        let dir = std::env::temp_dir().join(format!("baaz-usage-w8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let connection = open_at(&dir.join("baaz.db")).expect("temp ledger opens");
        let fixture = std::fs::read_to_string(format!(
            "{}/../../fixtures/claude-code/edit.jsonl",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("fixture reads");
        // The result frame's own totals, read off the raw JSON — the
        // oracle the fold must match exactly once.
        let (want_in, want_out, want_reasoning) = fixture
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| {
                value.get("type").and_then(serde_json::Value::as_str) == Some("result")
            })
            .map(|value| {
                let usage = value.get("usage").cloned().unwrap_or(serde_json::Value::Null);
                let uint =
                    |key: &str| usage.get(key).and_then(serde_json::Value::as_u64).unwrap_or(0);
                (
                    uint("input_tokens")
                        + uint("cache_read_input_tokens")
                        + uint("cache_creation_input_tokens"),
                    uint("output_tokens"),
                    usage
                        .get("output_tokens_details")
                        .and_then(|details| details.get("thinking_tokens"))
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0),
                )
            })
            .expect("the fixture carries a result frame");
        // The live path: every line through one fold, as the child stream
        // arrives.
        let mut fold = provider_claude_code::fold::ClaudeFold::new();
        let mut live = Vec::new();
        for line in fixture.lines() {
            let frame = provider_claude_code::frame::decode_line(line).expect("decodes");
            live.extend(fold.apply(&frame));
        }
        let mut finished: Vec<(String, TurnMeta)> = live
            .iter()
            .filter_map(|delta| match delta {
                aui_protocol::Delta::TurnFinished { turn_id, meta } => {
                    Some((turn_id.clone(), meta.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(finished.len(), 1, "one user turn finishes once, not per message");
        let (turn_id, meta) = finished.remove(0);
        let row = crate::provider_sessions::ledger_row(
            "sess-w8",
            "claude-code",
            "cursor-live",
            &turn_id,
            &meta,
        );
        assert!(record_turn(&connection, &row).expect("live turn records"));
        // One row with the result frame's totals, once — never tripled.
        let read = find_turn(&connection, "sess-w8", &turn_id).expect("row is there");
        assert_eq!(read.provider, "claude-code");
        assert_eq!(read.model, "claude-haiku-4-5-20251001");
        assert_eq!(read.tokens_in, want_in as i64);
        assert_eq!(read.tokens_out, want_out as i64);
        assert_eq!(read.reasoning_tokens, want_reasoning as i64);
        assert_eq!(count_for_session(&connection, "sess-w8"), 1);
        // The reopen path: the history lines (no `result` frame) on a
        // fresh fold, closed with stored footers and stamped with another
        // cursor — the same turn id, so the insert is a no-op.
        let mut replay_fold = provider_claude_code::fold::ClaudeFold::new();
        let mut replayed = Vec::new();
        for line in fixture.lines() {
            let is_result = serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .and_then(|value| {
                    value.get("type").and_then(serde_json::Value::as_str).map(str::to_owned)
                })
                .as_deref()
                == Some("result");
            if is_result {
                continue;
            }
            let frame = provider_claude_code::frame::decode_line(line).expect("decodes");
            replayed.extend(replay_fold.apply(&frame));
        }
        replayed.extend(replay_fold.finish_stored_turns());
        let replayed_finished: Vec<(String, TurnMeta)> = replayed
            .iter()
            .filter_map(|delta| match delta {
                aui_protocol::Delta::TurnFinished { turn_id, meta } => {
                    Some((turn_id.clone(), meta.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(replayed_finished.len(), 1, "the replayed turn closes once");
        assert_eq!(
            replayed_finished[0].0, turn_id,
            "replay reuses the live turn id or the ledger doubles"
        );
        let replay_row = crate::provider_sessions::ledger_row(
            "sess-w8",
            "claude-code",
            "cursor-replay",
            &replayed_finished[0].0,
            &replayed_finished[0].1,
        );
        assert!(
            !record_turn(&connection, &replay_row).expect("replay records"),
            "a replayed turn changes nothing"
        );
        assert_eq!(count_for_session(&connection, "sess-w8"), 1, "one row per turn");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Muse rows keep today's untagged shape: the tag column exists, but
    /// the muse lane never sets it.
    #[test]
    fn muse_rows_keep_the_untagged_shape() {
        let connection = memory();
        assert!(record_turn(&connection, &row("v:s:1", "t-1")).expect("record"));
        assert_eq!(find_turn(&connection, "s-1", "t-1").expect("row").provider, "");
    }

    /// The W5 migration arm: a version-2 ledger gains the tag column in
    /// one transaction, keeps every row (tagged blank), and takes tagged
    /// writes afterwards. Removing the migration leaves the stamp at 2
    /// and the tagged write failing on the missing column.
    #[test]
    fn a_version_2_ledger_gains_the_tag_column_with_blank_tags() {
        let dir = std::env::temp_dir()
            .join(format!("baaz-usage-v2-to-v3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("baaz.db");
        std::fs::create_dir_all(&dir).expect("temp dir");
        {
            let connection = Connection::open(&path).expect("v2 file opens");
            connection
                .execute_batch(
                    "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
                     INSERT INTO meta(key, value) VALUES ('schema_version', '2');
                     CREATE TABLE usage_turns(
                        session_id TEXT NOT NULL,
                        view_cursor TEXT NOT NULL,
                        turn_id TEXT NOT NULL,
                        finished_at_ms INTEGER NOT NULL,
                        model TEXT NOT NULL,
                        duration_ms INTEGER NOT NULL,
                        tokens_in INTEGER NOT NULL,
                        tokens_out INTEGER NOT NULL,
                        reasoning_tokens INTEGER NOT NULL,
                        cache_read_tokens INTEGER,
                        cache_write_tokens INTEGER,
                        cached_tokens INTEGER NOT NULL,
                        cost_usd REAL NOT NULL,
                        PRIMARY KEY (session_id, turn_id)
                     ) WITHOUT ROWID;",
                )
                .expect("v2 schema builds");
            let old = row("v:s:1", "t-1");
            connection
                .execute(
                    "INSERT INTO usage_turns(
                        session_id, view_cursor, turn_id, finished_at_ms, model, duration_ms,
                        tokens_in, tokens_out, reasoning_tokens,
                        cache_read_tokens, cache_write_tokens, cached_tokens, cost_usd
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        old.session_id,
                        old.view_cursor,
                        old.turn_id,
                        old.finished_at_ms,
                        old.model,
                        old.duration_ms,
                        old.tokens_in,
                        old.tokens_out,
                        old.reasoning_tokens,
                        old.cache_read_tokens,
                        old.cache_write_tokens,
                        old.cached_tokens,
                        old.cost_usd,
                    ],
                )
                .expect("v2 row writes");
        }
        let connection = open_at(&path).expect("migration opens");
        assert_eq!(schema_version(&connection).as_deref(), Some("3"));
        let kept = find_turn(&connection, "s-1", "t-1").expect("old row survives");
        assert_eq!(kept.tokens_in, 100);
        assert_eq!(kept.provider, "", "rows from before the tag read blank, never null");
        let tagged =
            row_from_finished("s-1", "v:s:2", "t-2", 1_700_000_001_000, &meta()).with_provider("claude-code");
        assert!(record_turn(&connection, &tagged).expect("tagged write lands"));
        assert_eq!(
            find_turn(&connection, "s-1", "t-2").expect("tagged row").provider,
            "claude-code"
        );
        assert_eq!(count_for_session(&connection, "s-1"), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_turn_the_provider_said_nothing_about_writes_null_caches() {
        let connection = memory();
        let mut unknown = meta();
        unknown.cache_read_tokens = None;
        unknown.cache_write_tokens = None;
        // "Said nothing" means all three, not two of three: `cached_tokens`
        // is a separate u64 counter, so the fixture has to zero it too or the
        // row under test is not the row this test's name describes.
        unknown.cached_tokens = 0;
        let row = row_from_finished("s-1", "v:s:1", "t-1", 1_700_000_000_000, &unknown);
        assert!(record_turn(&connection, &row).expect("record"));
        let read = find_turn(&connection, "s-1", "t-1").expect("row is there");
        assert_eq!(read.cache_read_tokens, None);
        assert_eq!(read.cache_write_tokens, None);
        assert_eq!(read.cached_tokens, 0);
    }

    #[test]
    fn writing_the_same_turn_twice_leaves_the_row_unchanged() {
        let connection = memory();
        assert!(record_turn(&connection, &row("v:s:1", "t-1")).expect("first record"));
        // The same turn re-recorded under a different cursor with different
        // contents: a replay, not an update. `ON CONFLICT DO UPDATE` would
        // rewrite the row; `DO NOTHING` must leave it byte-identical.
        let mut replay = row("v:s:2", "t-1");
        replay.model = "other-model".to_owned();
        replay.tokens_in = 999;
        replay.tokens_out = 999;
        replay.cache_read_tokens = Some(0);
        assert!(!record_turn(&connection, &replay).expect("replay records"));
        assert_eq!(count_for_session(&connection, "s-1"), 1);
        assert_eq!(
            find_turn(&connection, "s-1", "t-1"),
            Some(row("v:s:1", "t-1"))
        );
    }

    #[test]
    fn a_backfill_over_an_overlap_adds_only_the_new_rows() {
        let connection = memory();
        // Two turns recorded live as they finished.
        assert!(record_turn(&connection, &row("v:s:1", "t-1")).expect("live t1"));
        assert!(record_turn(&connection, &row("v:s:2", "t-2")).expect("live t2"));
        // The page carries the same two turns (re-recorded with different
        // payloads, as a fresh fold of the same events would) plus one new one.
        let mut again = row("v:s:1", "t-1");
        again.tokens_out = 5_000;
        let mut again2 = row("v:s:2", "t-2");
        again2.model = "drifted".to_owned();
        let fresh = row_from_finished("s-1", "v:s:3", "t-3", 1_700_000_001_000, &meta());
        for candidate in [&again, &again2, &fresh] {
            let _ = record_turn(&connection, candidate).expect("backfill records");
        }
        assert_eq!(count_for_session(&connection, "s-1"), 3);
        // The old rows are unchanged; only the new turn added a row.
        assert_eq!(
            find_turn(&connection, "s-1", "t-1"),
            Some(row("v:s:1", "t-1"))
        );
        assert_eq!(
            find_turn(&connection, "s-1", "t-2"),
            Some(row("v:s:2", "t-2"))
        );
        assert_eq!(find_turn(&connection, "s-1", "t-3"), Some(fresh));
    }

    #[test]
    fn the_same_turn_through_both_paths_writes_one_row() {
        // The owner's defect, replayed: one `turn_id` recorded through both
        // write paths, each choosing its cursor the way its call site does.
        // The live path (`session/events.rs` `record_usage`) takes ONE cursor
        // for a whole batch of deltas and stamps every finished turn with it;
        // the backfill path (the `view/page` handler in the same file) walks
        // events one at a time and uses each event's own cursor. For one turn
        // those are genuinely different cursors — and still one row.
        let connection = memory();
        let live = row_from_finished(
            "s-7",
            "v:live:42",
            "t-9",
            1_700_000_000_000,
            &TurnMeta {
                tokens_in: 22_633,
                ..meta()
            },
        );
        let backfilled = row_from_finished(
            "s-7",
            "v:page:915",
            "t-9",
            1_700_000_001_000,
            &TurnMeta {
                tokens_in: 22_633,
                ..meta()
            },
        );
        assert_ne!(
            live.view_cursor, backfilled.view_cursor,
            "the two paths must genuinely disagree about the cursor"
        );
        assert_eq!(live.turn_id, backfilled.turn_id);
        assert!(record_turn(&connection, &live).expect("live records"));
        assert!(
            !record_turn(&connection, &backfilled).expect("backfill records"),
            "the backfilled copy of a live-recorded turn is a no-op"
        );
        assert_eq!(count_for_session(&connection, "s-7"), 1);
        // The surviving row is the first write, named field by field: the
        // live cursor won, and the backfill changed nothing.
        let read = find_turn(&connection, "s-7", "t-9").expect("the row is there");
        assert_eq!(read.session_id, "s-7");
        assert_eq!(read.turn_id, "t-9");
        assert_eq!(read.view_cursor, "v:live:42");
        assert_eq!(read.finished_at_ms, 1_700_000_000_000);
        assert_eq!(read.model, "muse-spark");
        assert_eq!(read.duration_ms, 12_400);
        assert_eq!(read.tokens_in, 22_633);
        assert_eq!(read.tokens_out, 50);
        assert_eq!(read.reasoning_tokens, 7);
        assert_eq!(read.cache_read_tokens, Some(11));
        assert_eq!(read.cache_write_tokens, Some(13));
        assert_eq!(read.cached_tokens, 17);
    }

    #[test]
    fn summing_a_lived_and_backfilled_session_counts_each_turn_once() {
        // Three turns, each recorded live and then backfilled under a
        // different cursor — the overlap the old key double-counted.
        let connection = memory();
        let turns = [("t-1", 100_i64), ("t-2", 200_i64), ("t-3", 300_i64)];
        for (index, (turn, tokens_in)) in turns.iter().enumerate() {
            let live = row_from_finished(
                "s-9",
                &format!("v:live:{index}"),
                turn,
                1_700_000_000_000,
                &TurnMeta {
                    tokens_in: *tokens_in as u64,
                    ..meta()
                },
            );
            let backfilled = row_from_finished(
                "s-9",
                &format!("v:page:{}", index + 900),
                turn,
                1_700_000_001_000,
                &TurnMeta {
                    tokens_in: *tokens_in as u64,
                    ..meta()
                },
            );
            assert_ne!(live.view_cursor, backfilled.view_cursor);
            assert!(record_turn(&connection, &live).expect("live records"));
            let _ = record_turn(&connection, &backfilled).expect("backfill records");
        }
        assert_eq!(count_for_session(&connection, "s-9"), 3);
        let total: i64 = connection
            .query_row(
                "SELECT SUM(t.tokens_in) FROM turn t JOIN session s ON s.id = t.session_id
                 WHERE s.provider_session_id = 's-9'",
                [],
                |row| row.get(0),
            )
            .expect("sum reads");
        assert_eq!(total, 600, "the sum counts each distinct turn exactly once");
    }

    #[test]
    fn a_version_1_database_migrates_without_losing_history() {
        // A ledger written by the old key: two cursors, two turns, plus one
        // turn stored twice — the owner's shape.
        let dir =
            std::env::temp_dir().join(format!("baaz-usage-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("baaz.db");
        {
            let connection = Connection::open(&path).expect("v1 file opens");
            connection
                .execute_batch(
                    "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
                     INSERT INTO meta(key, value) VALUES ('schema_version', '1');
                     CREATE TABLE usage_turns(
                        session_id TEXT NOT NULL,
                        view_cursor TEXT NOT NULL,
                        turn_id TEXT NOT NULL,
                        finished_at_ms INTEGER NOT NULL,
                        model TEXT NOT NULL,
                        duration_ms INTEGER NOT NULL,
                        tokens_in INTEGER NOT NULL,
                        tokens_out INTEGER NOT NULL,
                        reasoning_tokens INTEGER NOT NULL,
                        cache_read_tokens INTEGER,
                        cache_write_tokens INTEGER,
                        cached_tokens INTEGER NOT NULL,
                        cost_usd REAL NOT NULL,
                        PRIMARY KEY (session_id, view_cursor)
                     ) WITHOUT ROWID;",
                )
                .expect("v1 schema builds");
            for (cursor, turn, tokens) in [
                ("v:s:1", "t-1", 100),
                ("v:s:2", "t-2", 200),
                ("v:s:3", "t-2", 200),
            ] {
                let meta = TurnMeta {
                    tokens_in: tokens,
                    ..meta()
                };
                let row = row_from_finished("s-1", cursor, turn, 1_700_000_000_000, &meta);
                connection
                    .execute(
                        "INSERT INTO usage_turns(
                            session_id, view_cursor, turn_id, finished_at_ms, model, duration_ms,
                            tokens_in, tokens_out, reasoning_tokens,
                            cache_read_tokens, cache_write_tokens, cached_tokens, cost_usd
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                        params![
                            row.session_id,
                            row.view_cursor,
                            row.turn_id,
                            row.finished_at_ms,
                            row.model,
                            row.duration_ms,
                            row.tokens_in,
                            row.tokens_out,
                            row.reasoning_tokens,
                            row.cache_read_tokens,
                            row.cache_write_tokens,
                            row.cached_tokens,
                            row.cost_usd,
                        ],
                    )
                    .expect("v1 row writes");
            }
        }
        let connection = open_at(&path).expect("migration opens");
        let version: String = connection
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .expect("version is stamped");
        assert_eq!(version, "3");
        // The doubled turn collapsed to one row; the other history survived.
        assert_eq!(count_for_session(&connection, "s-1"), 2);
        let kept = find_turn(&connection, "s-1", "t-2").expect("t-2 survives");
        assert_eq!(kept.view_cursor, "v:s:2");
        assert_eq!(kept.tokens_in, 200);
        assert_eq!(
            find_turn(&connection, "s-1", "t-1"),
            Some(row("v:s:1", "t-1"))
        );
        // And new writes keep working on the migrated file.
        assert!(
            record_turn(&connection, &row("v:s:9", "t-9"))
                .expect("post-migration write records")
        );
        assert_eq!(count_for_session(&connection, "s-1"), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn null_cache_tokens_survive_and_differ_from_zero() {
        let connection = memory();
        let mut unknown = meta();
        unknown.cache_read_tokens = None;
        unknown.cache_write_tokens = None;
        let nulls = row_from_finished("s-1", "v:s:1", "t-1", 1_700_000_000_000, &unknown);
        let mut zeroed = meta();
        zeroed.cache_read_tokens = Some(0);
        zeroed.cache_write_tokens = Some(0);
        let zeros = row_from_finished("s-1", "v:s:2", "t-2", 1_700_000_000_000, &zeroed);
        assert!(record_turn(&connection, &nulls).expect("nulls record"));
        assert!(record_turn(&connection, &zeros).expect("zeros record"));
        let read_nulls = find_turn(&connection, "s-1", "t-1").expect("nulls row");
        let read_zeros = find_turn(&connection, "s-1", "t-2").expect("zeros row");
        assert_eq!(read_nulls.cache_read_tokens, None);
        assert_eq!(read_zeros.cache_read_tokens, Some(0));
        assert_ne!(read_nulls.cache_read_tokens, read_zeros.cache_read_tokens);
        assert_ne!(read_nulls.cache_write_tokens, read_zeros.cache_write_tokens);
    }

    #[test]
    fn an_unopenable_database_records_nothing_and_raises_nothing() {
        // The parent is a file, not a directory, so no database can be
        // created there. The recorder must log and carry on — no panic, no
        // error, and nothing for the caller to handle.
        let dir = std::env::temp_dir().join(format!("baaz-usage-unopenable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"not a directory").expect("blocker file");
        let path = blocker.join("baaz.db");
        record_at(path.clone(), vec![row("v:s:1", "t-1")]);
        record_at(path.clone(), vec![row("v:s:1", "t-1"), row("v:s:2", "t-2")]);
        crate::db::flush();
        assert!(!path.exists(), "no database was created where none can live");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A ledger stamped by a build newer than any that kept one is left
    /// exactly as it is, not copied; the database still opens and records
    /// into `turn`.
    #[test]
    fn a_ledger_this_build_has_never_seen_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("baaz-usage-future-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("baaz.db");
        crate::db::as_writer(|| {
            let connection = Connection::open(&path).expect("raw open");
            connection
                .execute_batch(
                    "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
                     INSERT INTO meta VALUES ('schema_version', '999');
                     CREATE TABLE usage_turns(session_id TEXT, turn_id TEXT, future TEXT);
                     INSERT INTO usage_turns VALUES ('s-1', 't-1', 'x');",
                )
                .expect("a future ledger");
        });
        let connection = open_at(&path).expect("the database opens");
        let future: i64 = connection.query_row("SELECT COUNT(*) FROM usage_turns", [], |row| row.get(0)).unwrap();
        assert_eq!(future, 1, "the unknown ledger is untouched");
        assert_eq!(count_for_session(&connection, "s-1"), 0, "and not copied");
        assert!(record_turn(&connection, &row("v:s:1", "t-2")).expect("records"));
        assert_eq!(count_for_session(&connection, "s-1"), 1);
        drop(connection);
        let _ = std::fs::remove_dir_all(&dir);
    }


    /// A version-1 file with the owner's shape: one turn stored twice under
    /// two cursors, plus one single turn.
    fn build_v1_db(path: &std::path::Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("temp dir");
        }
        let connection = Connection::open(path).expect("v1 file opens");
        connection
            .execute_batch(
                "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO meta(key, value) VALUES ('schema_version', '1');
                 CREATE TABLE usage_turns(
                    session_id TEXT NOT NULL,
                    view_cursor TEXT NOT NULL,
                    turn_id TEXT NOT NULL,
                    finished_at_ms INTEGER NOT NULL,
                    model TEXT NOT NULL,
                    duration_ms INTEGER NOT NULL,
                    tokens_in INTEGER NOT NULL,
                    tokens_out INTEGER NOT NULL,
                    reasoning_tokens INTEGER NOT NULL,
                    cache_read_tokens INTEGER,
                    cache_write_tokens INTEGER,
                    cached_tokens INTEGER NOT NULL,
                    cost_usd REAL NOT NULL,
                    PRIMARY KEY (session_id, view_cursor)
                 ) WITHOUT ROWID;",
            )
            .expect("v1 schema builds");
        for (cursor, turn, tokens) in [("v:s:1", "t-1", 100), ("v:s:2", "t-2", 200), ("v:s:3", "t-2", 200)] {
            let meta = TurnMeta {
                tokens_in: tokens,
                ..meta()
            };
            let row = row_from_finished("s-1", cursor, turn, 1_700_000_000_000, &meta);
            connection
                .execute(
                    "INSERT INTO usage_turns(
                        session_id, view_cursor, turn_id, finished_at_ms, model, duration_ms,
                        tokens_in, tokens_out, reasoning_tokens,
                        cache_read_tokens, cache_write_tokens, cached_tokens, cost_usd
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        row.session_id,
                        row.view_cursor,
                        row.turn_id,
                        row.finished_at_ms,
                        row.model,
                        row.duration_ms,
                        row.tokens_in,
                        row.tokens_out,
                        row.reasoning_tokens,
                        row.cache_read_tokens,
                        row.cache_write_tokens,
                        row.cached_tokens,
                        row.cost_usd,
                    ],
                )
                .expect("v1 row writes");
        }
    }

    /// Seed a version-1 ledger with exactly the rows given, as
    /// `(cursor, turn, tokens_in, finished_at_ms)`. The tie-break tests need
    /// to vary token counts and write times per row, which `build_v1_db`'s
    /// fixed shape cannot express.
    fn build_v1_rows(path: &std::path::Path, rows: &[(&str, &str, u64, i64)]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("temp dir");
        }
        let connection = Connection::open(path).expect("v1 file opens");
        connection
            .execute_batch(
                "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO meta(key, value) VALUES ('schema_version', '1');
                 CREATE TABLE usage_turns(
                    session_id TEXT NOT NULL,
                    view_cursor TEXT NOT NULL,
                    turn_id TEXT NOT NULL,
                    finished_at_ms INTEGER NOT NULL,
                    model TEXT NOT NULL,
                    duration_ms INTEGER NOT NULL,
                    tokens_in INTEGER NOT NULL,
                    tokens_out INTEGER NOT NULL,
                    reasoning_tokens INTEGER NOT NULL,
                    cache_read_tokens INTEGER,
                    cache_write_tokens INTEGER,
                    cached_tokens INTEGER NOT NULL,
                    cost_usd REAL NOT NULL,
                    PRIMARY KEY (session_id, view_cursor)
                 ) WITHOUT ROWID;",
            )
            .expect("v1 schema builds");
        for (cursor, turn, tokens, finished) in rows {
            let meta = TurnMeta {
                tokens_in: *tokens,
                ..meta()
            };
            let row = row_from_finished("s-1", cursor, turn, *finished, &meta);
            connection
                .execute(
                    "INSERT INTO usage_turns(
                        session_id, view_cursor, turn_id, finished_at_ms, model, duration_ms,
                        tokens_in, tokens_out, reasoning_tokens,
                        cache_read_tokens, cache_write_tokens, cached_tokens, cost_usd
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        row.session_id,
                        row.view_cursor,
                        row.turn_id,
                        row.finished_at_ms,
                        row.model,
                        row.duration_ms,
                        row.tokens_in,
                        row.tokens_out,
                        row.reasoning_tokens,
                        row.cache_read_tokens,
                        row.cache_write_tokens,
                        row.cached_tokens,
                        row.cost_usd,
                    ],
                )
                .expect("v1 row writes");
        }
    }

    /// Migrate a one-off v1 ledger built from `rows` and return the surviving
    /// row for `turn`.
    fn migrate_and_take(label: &str, rows: &[(&str, &str, u64, i64)], turn: &str) -> UsageRow {
        let dir = std::env::temp_dir().join(format!(
            "baaz-usage-tiebreak-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("baaz.db");
        build_v1_rows(&path, rows);
        let connection = open_at(&path).expect("migration opens");
        let kept = find_turn(&connection, "s-1", turn).expect("the turn survives");
        assert_eq!(
            count_for_session(&connection, "s-1"),
            1,
            "the duplicate pair must collapse to exactly one row"
        );
        drop(connection);
        let _ = std::fs::remove_dir_all(&dir);
        kept
    }

    /// The owner's real pair, in the orientation their database actually held.
    ///
    /// Cursor `:69` carried 92,278 tokens and `:76` carried 0. The old
    /// ordering on `view_cursor` alone happened to keep `:69`, so the ledger
    /// lost 22,633 tokens rather than 114,911. This test passed before the
    /// tie-break changed and must keep passing after it — it is the
    /// regression half of the pair, and the only one of these four that the
    /// old ordering also satisfied.
    #[test]
    fn the_real_duplicate_pair_keeps_the_row_that_has_the_tokens() {
        let kept = migrate_and_take(
            "real",
            &[
                ("v:s:69", "t-dup", 92_278, 1_700_000_000_000),
                ("v:s:76", "t-dup", 0, 1_700_000_000_000),
            ],
            "t-dup",
        );
        assert_eq!(kept.tokens_in, 92_278);
        assert_eq!(kept.view_cursor, "v:s:69");
    }

    /// The same pair the other way round — and this is the one that matters.
    ///
    /// Nothing about `view_cursor` says which copy has the data, so the pair
    /// could equally have landed with the zero-token row on the smaller
    /// cursor. Against the old `ORDER BY session_id, view_cursor` this test
    /// FAILS: it keeps `:69`, the empty copy, and silently discards 92,278
    /// tokens. Confirmed by reverting the ordering and watching it fail.
    #[test]
    fn the_real_pair_reversed_still_keeps_the_row_that_has_the_tokens() {
        let kept = migrate_and_take(
            "mirror",
            &[
                ("v:s:69", "t-dup", 0, 1_700_000_000_000),
                ("v:s:76", "t-dup", 92_278, 1_700_000_000_000),
            ],
            "t-dup",
        );
        assert_eq!(
            kept.tokens_in, 92_278,
            "the copy carrying real tokens must win regardless of its cursor"
        );
        assert_eq!(kept.view_cursor, "v:s:76");
    }

    /// Why the cursor was never a safe ordering, in one line: it is a string,
    /// so `:9` sorts *after* `:10`. Two copies of the same turn written nine
    /// and ten turns into a session compare backwards, and under the old rule
    /// the empty one would have won on a coin-flip of digit width.
    #[test]
    fn a_cursor_digit_width_no_longer_decides_which_copy_survives() {
        assert!("v:s:9" > "v:s:10", "the premise: string order, not numeric");
        let kept = migrate_and_take(
            "width",
            &[
                ("v:s:9", "t-dup", 4_242, 1_700_000_000_000),
                ("v:s:10", "t-dup", 0, 1_700_000_000_000),
            ],
            "t-dup",
        );
        assert_eq!(kept.tokens_in, 4_242);
        assert_eq!(kept.view_cursor, "v:s:9");
    }

    /// When both copies carry real figures the cursor still decides nothing:
    /// the later write saw more, so chronology breaks the tie.
    #[test]
    fn two_real_copies_of_one_turn_keep_the_later_write() {
        let kept = migrate_and_take(
            "chrono",
            &[
                ("v:s:1", "t-dup", 100, 1_700_000_000_000),
                ("v:s:2", "t-dup", 900, 1_700_000_009_000),
            ],
            "t-dup",
        );
        assert_eq!(kept.tokens_in, 900);
        assert_eq!(kept.view_cursor, "v:s:2");
    }

    /// A version-3 ledger as builds before `baaz.db`'s own schema left it:
    /// `usage_turns` stamped 3, holding `rows`. Raw, on the test's thread.
    fn legacy_v3(path: &std::path::Path, rows: &[UsageRow]) -> Connection {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("temp dir");
        let mut connection = Connection::open(path).expect("raw open");
        connection.execute_batch("CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);").expect("meta");
        stamp_fresh_v3(&mut connection).expect("a v3 ledger");
        for row in rows {
            connection
                .execute(
                    "INSERT INTO usage_turns(
                        session_id, view_cursor, turn_id, finished_at_ms, model, duration_ms,
                        tokens_in, tokens_out, reasoning_tokens,
                        cache_read_tokens, cache_write_tokens, cached_tokens, cost_usd, provider
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![
                        row.session_id,
                        row.view_cursor,
                        row.turn_id,
                        row.finished_at_ms,
                        row.model,
                        row.duration_ms,
                        row.tokens_in,
                        row.tokens_out,
                        row.reasoning_tokens,
                        row.cache_read_tokens,
                        row.cache_write_tokens,
                        row.cached_tokens,
                        row.cost_usd,
                        row.provider,
                    ],
                )
                .expect("a legacy row");
        }
        connection
    }

    fn schema_version(connection: &Connection) -> Option<String> {
        connection
            .query_row("SELECT value FROM meta WHERE key = 'schema_version'", [], |row| {
                row.get(0)
            })
            .ok()
    }

    /// The migrated ledger both original turns reach, the doubled turn
    /// collapsed smallest-cursor-first — and the ledger is alive: new writes
    /// land.
    fn assert_migrated_ledger(connection: &Connection) {
        assert_eq!(schema_version(connection).as_deref(), Some("3"));
        assert_eq!(count_for_session(connection, "s-1"), 2);
        assert_eq!(
            find_turn(connection, "s-1", "t-1"),
            Some(row("v:s:1", "t-1"))
        );
        let kept = find_turn(connection, "s-1", "t-2").expect("t-2 survives");
        assert_eq!(kept.view_cursor, "v:s:2");
        assert_eq!(kept.tokens_in, 200);
        let total: i64 = connection
            .query_row(
                // The legacy table is copied into `turn` and, fully
                // copied, dropped at baaz.db version 4 (docs/85 10.8).
                "SELECT SUM(t.tokens_in) FROM turn t JOIN session s ON s.id = t.session_id
                 WHERE s.provider_session_id = 's-1' AND t.role = 'assistant'",
                [],
                |row| row.get(0),
            )
            .expect("sum reads");
        assert_eq!(total, 300, "no turn counted twice, none lost");
        assert!(
            record_turn(connection, &row("v:s:9", "t-9")).expect("write after open"),
            "the ledger takes new writes afterwards"
        );
        assert_eq!(count_for_session(connection, "s-1"), 3);
    }

    #[test]
    fn an_interrupted_migration_at_any_statement_boundary_loses_no_history() {
        // The four statements the old code ran outside any transaction,
        // replayed directly: after each prefix the process "dies" (the
        // connection closes with the rest never run) and the next launch's
        // `open_at` must bring every original row back. The rename-only
        // prefix is the silent-loss case: an empty v2 stamped over orphaned
        // history must be unreachable.
        const STATEMENTS: [&str; 4] = [
            "ALTER TABLE usage_turns RENAME TO usage_turns_v1;",
            LEDGER_DDL_V3,
            COPY_V1_TO_V2,
            "DROP TABLE usage_turns_v1;",
        ];
        for (index, _) in STATEMENTS.iter().enumerate() {
            let dir = std::env::temp_dir().join(format!(
                "baaz-usage-d1fix-boundary-{}-{}",
                std::process::id(),
                index
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let path = dir.join("baaz.db");
            build_v1_db(&path);
            {
                let connection = Connection::open(&path).expect("reopen");
                for statement in &STATEMENTS[..=index] {
                    connection.execute_batch(statement).expect("prefix replays");
                }
            }
            let connection =
                open_at(&path).expect("open_at recovers after a kill at any boundary");
            assert_migrated_ledger(&connection);
            assert!(
                !table_exists(&connection, "usage_turns_v1").expect("backup check"),
                "no backup table is left behind"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn an_interrupted_migration_leaves_the_v1_database_untouched() {
        // The seam stops the real migration after each of its four
        // statements. Because the swap runs in one transaction, the half
        // state never lands: no backup table, every original row still in
        // the live table, the stamp still 1 — and the retry completes.
        // Without the transaction this fails: the backup exists and the live
        // table is renamed away, empty, or half-copied.
        for after in 1..=4 {
            let dir = std::env::temp_dir().join(format!(
                "baaz-usage-d1fix-seam-{}-{}",
                std::process::id(),
                after
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let path = dir.join("baaz.db");
            build_v1_db(&path);
            {
                let mut connection = Connection::open(&path).expect("reopen");
                migrate_interrupted_after(&mut connection, after)
                    .expect_err("the interruption fails the migration");
                assert!(
                    !table_exists(&connection, "usage_turns_v1").expect("backup check"),
                    "interruption after statement {after} leaves no backup table"
                );
                let count: i64 = connection
                    .query_row("SELECT COUNT(*) FROM usage_turns", [], |row| row.get(0))
                    .expect("the live table is still there");
                assert_eq!(count, 3, "every original row is still in place");
                assert_eq!(
                    schema_version(&connection).as_deref(),
                    Some("1"),
                    "the stamp never moved"
                );
            }
            let connection = open_at(&path).expect("the retry completes");
            assert_migrated_ledger(&connection);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_leftover_backup_from_an_interrupted_attempt_recovers() {
        // The stuck states the old code left behind: both tables present
        // with a complete copy already in the live table, stamped 1 — every
        // future launch used to die on the leftover name. Now it merges and
        // moves on, with the row count right.
        let dir =
            std::env::temp_dir().join(format!("baaz-usage-d1fix-leftover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("baaz.db");
        build_v1_db(&path);
        {
            let connection = Connection::open(&path).expect("reopen");
            connection
                .execute_batch("ALTER TABLE usage_turns RENAME TO usage_turns_v1;")
                .expect("rename");
            connection.execute_batch(LEDGER_DDL_V3).expect("rebuild");
            connection.execute(COPY_V1_TO_V2, []).expect("copy");
        }
        let connection = open_at(&path).expect("a leftover backup recovers, not errors");
        assert_migrated_ledger(&connection);
        assert!(
            !table_exists(&connection, "usage_turns_v1").expect("backup check"),
            "the backup is dropped after recovery"
        );
        let _ = std::fs::remove_dir_all(&dir);

        // The same leftover beside a stamped v3 drains into the live table:
        // the live row wins, the backup only fills gaps, nothing is lost.
        let dir2 =
            std::env::temp_dir().join(format!("baaz-usage-d1fix-drain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir2);
        let path2 = dir2.join("baaz.db");
        {
            let connection = legacy_v3(&path2, &[row("v:s:1", "t-1")]);
            connection
                .execute_batch(
                    "CREATE TABLE usage_turns_v1 AS SELECT * FROM usage_turns WHERE 0;",
                )
                .expect("empty backup shell");
            let extra = row("v:s:2", "t-2");
            connection
                .execute(
                    "INSERT INTO usage_turns_v1(
                        session_id, view_cursor, turn_id, finished_at_ms, model, duration_ms,
                        tokens_in, tokens_out, reasoning_tokens,
                        cache_read_tokens, cache_write_tokens, cached_tokens, cost_usd
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        extra.session_id,
                        extra.view_cursor,
                        extra.turn_id,
                        extra.finished_at_ms,
                        extra.model,
                        extra.duration_ms,
                        extra.tokens_in,
                        extra.tokens_out,
                        extra.reasoning_tokens,
                        extra.cache_read_tokens,
                        extra.cache_write_tokens,
                        extra.cached_tokens,
                        extra.cost_usd,
                    ],
                )
                .expect("backup row writes");
        }
        let connection = open_at(&path2).expect("a stamped v3 with a backup drains it");
        assert_eq!(find_turn(&connection, "s-1", "t-1"), Some(row("v:s:1", "t-1")));
        assert_eq!(find_turn(&connection, "s-1", "t-2"), Some(row("v:s:2", "t-2")));
        assert!(
            !table_exists(&connection, "usage_turns_v1").expect("backup check"),
            "the backup is dropped after draining"
        );
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn a_garbage_or_missing_schema_version_never_silently_kills_the_ledger() {
        // A populated v1 ledger whose stamp is garbage, and one whose stamp
        // row is missing entirely: `open_at` must migrate (so `record_turn`
        // works afterwards) — never take the fresh-install branch, stamp a
        // v2 over the v1 key, and leave the ledger silently dead.
        for (tag, stamp) in [("garbage", Some("garbage")), ("missing", None)] {
            let dir = std::env::temp_dir().join(format!(
                "baaz-usage-d1fix-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let path = dir.join("baaz.db");
            build_v1_db(&path);
            {
                let connection = Connection::open(&path).expect("reopen");
                match stamp {
                    Some(value) => {
                        connection
                            .execute(
                                "UPDATE meta SET value = ?1 WHERE key = 'schema_version'",
                                params![value],
                            )
                            .expect("garbage stamp writes");
                    }
                    None => {
                        connection
                            .execute("DELETE FROM meta WHERE key = 'schema_version'", [])
                            .expect("stamp row deletes");
                    }
                }
            }
            let connection = open_at(&path)
                .expect("an unreadable stamp on a v1 ledger migrates, not silent death");
            assert_migrated_ledger(&connection);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // A garbage stamp on a healthy v3 ledger re-stamps it: the rows are
        // intact and new writes land.
        let dir =
            std::env::temp_dir().join(format!("baaz-usage-d1fix-garbage-v2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("baaz.db");
        {
            let connection = legacy_v3(&path, &[row("v:s:1", "t-1")]);
            connection
                .execute("UPDATE meta SET value = 'garbage' WHERE key = 'schema_version'", [])
                .expect("garbage stamp writes");
        }
        let connection = open_at(&path).expect("a garbage stamp on v3 re-stamps");
        assert_eq!(find_turn(&connection, "s-1", "t-1"), Some(row("v:s:1", "t-1")));
        assert!(
            record_turn(&connection, &row("v:s:2", "t-2")).expect("t-2 records"),
            "the ledger takes new writes afterwards"
        );
        assert_eq!(schema_version(&connection).as_deref(), Some("3"));
        let _ = std::fs::remove_dir_all(&dir);

        // A garbage stamp on a table of unknown shape is left alone, the
        // stamp untouched — never a silent v2 over a foreign table — and
        // nothing of it is copied.
        let dir =
            std::env::temp_dir().join(format!("baaz-usage-d1fix-garbage-odd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("baaz.db");
        {
            std::fs::create_dir_all(&dir).expect("temp dir");
            let connection = Connection::open(&path).expect("odd file opens");
            connection
                .execute_batch(
                    "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
                     INSERT INTO meta(key, value) VALUES ('schema_version', 'garbage');
                     CREATE TABLE usage_turns(id TEXT PRIMARY KEY, note TEXT);
                     INSERT INTO usage_turns(id, note) VALUES ('a', 'foreign');",
                )
                .expect("odd schema builds");
        }
        let opened = open_at(&path).expect("the database opens without the foreign ledger");
        assert_eq!(count_for_session(&opened, "a"), 0, "nothing of it is copied");
        drop(opened);
        {
            let connection = Connection::open(&path).expect("reopen");
            assert_eq!(
                schema_version(&connection).as_deref(),
                Some("garbage"),
                "the refusal stamps nothing"
            );
            let count: i64 = connection
                .query_row("SELECT COUNT(*) FROM usage_turns", [], |row| row.get(0))
                .expect("foreign table intact");
            assert_eq!(count, 1);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
