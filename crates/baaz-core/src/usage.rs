//! Usage history: one row per finished turn, keyed on the turn (Task D1).
//!
//! The live and backfill paths both record turns in `baaz.db`. The key
//! is the session and turn id, so replaying a finished turn is idempotent.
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
use rusqlite::Connection;

/// `~/Library/Application Support/baaz/baaz.db` — a new file beside
/// `search.db`, not a table inside it (see the module docs for why).
pub fn db_path() -> PathBuf {
    crate::db::path()
}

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

}
