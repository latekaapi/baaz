//! The `usage_daily` table: the `turn` ledger rolled up by
//! day, provider, model and project, for the Usage page's 7/30/90-day
//! tables. The ledger stays the truth; the roll-up is refreshed from it
//! ([`refresh`]: every day on first fill, then the last two days, which are
//! the only ones a new turn can land in).
//!
//! Not keyed by session id: rows are per day × provider × model × project.

use rusqlite::{params, Connection};

/// A day as the table keys it (`2026-11-26`, local time), from ms.
pub fn day_of(ms: i64) -> String {
    use chrono::TimeZone as _;
    chrono::Local.timestamp_millis_opt(ms).single().map(|t| t.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

/// The model key of a turn that ran on its provider's default model and
/// named none (Muse on its default): `<provider>:default`, which the page
/// words as "<Provider> default" (docs/90 9.5), never "Unknown".
pub const DEFAULT_MODEL_SUFFIX: &str = ":default";

// The ledger freezes both billing and cost source on first write. An
// explicit zero is free. Earlier writers could leave an unknown zero.
// Both the daily cache and worker totals must count the same events.
const EVENTS: &str = "(SELECT *, cost_usd IS NULL OR (cost_usd = 0 AND cost_source = 'unknown') AS missing
    FROM turn WHERE role IN ('assistant', 'compaction') AND finished_at IS NOT NULL) t";

const SPEND: &str = "COUNT(*) FILTER (WHERE t.role = 'assistant'),
    COALESCE(SUM(t.tokens_in), 0), COALESCE(SUM(t.tokens_out), 0),
    COALESCE(SUM(MAX(COALESCE(t.cache_read, 0), COALESCE(t.cached_tokens, 0))), 0),
    COALESCE(SUM(t.cost_usd) FILTER (WHERE t.billing = ?1), 0),
    COALESCE(SUM(t.cost_usd) FILTER (WHERE COALESCE(t.billing, '') <> ?1), 0),
    COUNT(*) FILTER (WHERE t.role = 'assistant' AND t.billing = ?1 AND t.missing),
    COUNT(*) FILTER (WHERE COALESCE(t.billing, '') <> 'subscription' AND t.missing)";

/// Bring the roll-up up to date with the ledger as of `now` (ms): all days
/// when it is empty, else the last two days. A cost counts as billed only
/// when the turn's login paid per token; any other reported cost (a
/// subscription, or a turn from before the billing column) is an
/// estimate at API prices.
pub fn refresh(conn: &Connection, now: i64) -> rusqlite::Result<()> {
    super::check_writer("refresh usage_daily");
    let empty: bool = conn.query_row("SELECT NOT EXISTS(SELECT 1 FROM usage_daily)", [], |row| row.get(0))?;
    let from = if empty { String::new() } else { day_of(now - 86_400_000) };
    conn.execute("DELETE FROM usage_daily WHERE day >= ?1", params![from])?;
    // Use the larger cached-input count: some providers report it twice.
    conn.execute(
        &format!("INSERT INTO usage_daily(day, provider, model, project, turns, tokens_in, tokens_out, cache_read,
                                         cost_usd, estimate_usd, unpriced_turns, missing_costs, legacy_unpriced)
         SELECT date(t.finished_at / 1000, 'unixepoch', 'localtime') AS day,
                COALESCE(NULLIF(t.provider, ''), s.provider_key, '') AS provider,
                COALESCE(NULLIF(t.model, ''), COALESCE(NULLIF(t.provider, ''), s.provider_key, '') || ?3) AS model,
                COALESCE(s.project_id, '') AS project,
                {SPEND}, COUNT(*) FILTER (WHERE t.billing IS NULL AND t.role = 'assistant' AND t.missing)
         FROM {EVENTS} LEFT JOIN session s ON s.id = t.session_id
         WHERE date(t.finished_at / 1000, 'unixepoch', 'localtime') >= ?2
         GROUP BY 1, 2, 3, 4"),
        params![provider::BillingMode::PerToken.as_str(), from, DEFAULT_MODEL_SUFFIX],
    )?;
    Ok(())
}

/// What a table on the page is split by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Day,
    Model,
    Project,
    Provider,
}

/// One row of a table: its key and its totals.
#[derive(Clone, Debug, PartialEq)]
pub struct Totals {
    pub key: String,
    pub turns: i64,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub cache_read: i64,
    /// What was billed: reported cost of turns whose login pays per token.
    pub cost_usd: f64,
    /// Reported cost of every other turn — a subscription's — which is an
    /// estimate at API prices, not money spent (docs/90 9.5).
    pub estimate_usd: f64,
    /// Turns on a provider whose login pays per token that reported no
    /// cost (Muse's frames carry none): billed, at an amount Baaz was not
    /// told (A-056). Never "included".
    pub unpriced_turns: i64,
    /// Missing amounts outside a known subscription, including unpriced
    /// turns, compactions and events whose billing mode is unknown.
    pub missing_costs: i64,
}

impl Totals {
    /// Cached input as a share of all input, 0–100.
    pub fn cache_pct(&self) -> u32 {
        let all = self.tokens_in.max(self.cache_read).max(1);
        ((self.cache_read as f64 / all as f64) * 100.0).round().min(100.0) as u32
    }
}

/// The last `days` days (today included) split `by`, largest first (newest
/// first for days). An explicit historical per-token list can classify
/// legacy rows without a billing column. Never use the current login.
pub fn totals(conn: &Connection, by: By, days: u32, now: i64, legacy_per_token: &[&str]) -> rusqlite::Result<Vec<Totals>> {
    let from = day_of(now - (days.saturating_sub(1) as i64) * 86_400_000);
    let (key, order) = match by {
        By::Day => ("day", "day DESC"),
        By::Model => ("model", "SUM(tokens_in + tokens_out) DESC"),
        By::Project => ("project", "SUM(tokens_in + tokens_out) DESC"),
        By::Provider => ("provider", "SUM(tokens_in + tokens_out) DESC"),
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT {key}, SUM(turns), SUM(tokens_in), SUM(tokens_out), SUM(cache_read), SUM(cost_usd), SUM(estimate_usd),
                SUM(unpriced_turns + CASE WHEN instr(?2, ',' || provider || ',') > 0 THEN legacy_unpriced ELSE 0 END),
                SUM(missing_costs)
         FROM usage_daily WHERE day >= ?1 GROUP BY {key} ORDER BY {order}"
    ))?;
    let per_token = format!(",{},", legacy_per_token.join(","));
    let rows = stmt.query_map(params![from, per_token], read_totals)?;
    rows.collect()
}

fn read_totals(row: &rusqlite::Row<'_>) -> rusqlite::Result<Totals> {
    Ok(Totals {
        key: row.get(0)?, turns: row.get(1)?,
        tokens_in: row.get(2)?, tokens_out: row.get(3)?, cache_read: row.get(4)?,
        cost_usd: row.get(5)?, estimate_usd: row.get(6)?,
        unpriced_turns: row.get(7)?, missing_costs: row.get(8)?,
    })
}

/// Resolve worker attempts to the ledger's session UUIDs. Count a session
/// only once even if it is also watched. An old unscoped worker is usable
/// only when its id belongs to a single provider.
pub fn worker_totals(conn: &Connection, tasks: &[crate::tasks::Task]) -> rusqlite::Result<Totals> {
    use rusqlite::OptionalExtension as _;
    let mut ids = std::collections::BTreeSet::new();
    for task in tasks {
        let current = task.worker_session.as_deref().map(|id| (Some(task.provider.as_str()), id));
        for (provider, id) in current.into_iter().chain(task.past_workers.iter().map(|past| past.key())) {
            let legacy: String;
            let key = match provider {
                Some(key) => key,
                None => {
                    let Some(only) = conn.query_row(
                        "SELECT MIN(provider_key) FROM session WHERE provider_session_id = ?1 HAVING COUNT(*) = 1",
                        [id], |row| row.get(0),
                    ).optional()? else { continue };
                    legacy = only;
                    &legacy
                }
            };
            if let Some(uuid) = super::sessions::exact_row(conn, key, id)? {
                ids.insert(uuid);
            }
        }
    }
    sessions_totals(conn, &ids.into_iter().collect::<Vec<_>>())
}

/// What `sessions` spent together, over every finished turn of theirs (a
/// lead's workers, docs/95 8.2): tokens, the cost billed per token, the
/// estimate at API prices of the rest, and the per-token turns that
/// reported no cost (A-056), as [`totals`] counts them. `key` is empty.
pub fn sessions_totals(conn: &Connection, sessions: &[String]) -> rusqlite::Result<Totals> {
    let mut sum = Totals { key: String::new(), turns: 0, tokens_in: 0, tokens_out: 0, cache_read: 0, cost_usd: 0.0, estimate_usd: 0.0, unpriced_turns: 0, missing_costs: 0 };
    let per_token = provider::BillingMode::PerToken.as_str();
    let mut stmt = conn.prepare_cached(&format!("SELECT '', {SPEND} FROM {EVENTS} WHERE t.session_id = ?2"))?;
    for session in sessions {
        let one = stmt.query_row(params![per_token, session], read_totals)?;
        sum.turns += one.turns;
        sum.tokens_in += one.tokens_in;
        sum.tokens_out += one.tokens_out;
        sum.cache_read += one.cache_read;
        sum.cost_usd += one.cost_usd;
        sum.estimate_usd += one.estimate_usd;
        sum.unpriced_turns += one.unpriced_turns;
        sum.missing_costs += one.missing_costs;
    }
    Ok(sum)
}

/// The capture fixture (probe builds only): thirty days of
/// turns across three providers, four models and two projects, ending at
/// `now` (ms), so the Usage page's table reads like a used week.
#[cfg(feature = "probe")]
pub fn insert_fixture(conn: &Connection, now: i64) -> rusqlite::Result<()> {
    super::check_writer("usage fixture");
    conn.execute_batch(
        "INSERT OR IGNORE INTO session(provider_key, provider_session_id, id, project_id) VALUES
            ('claude-code', 'fx-a', 'fx-usage-a', 'p-acme-web'),
            ('codex', 'fx-b', 'fx-usage-b', 'p-acme-web'),
            ('muse', 'fx-c', 'fx-usage-c', 'p-harness'),
            ('claude-code', 'fx-d', 'fx-usage-d', 'p-harness');",
    )?;
    let day = 86_400_000;
    let rows: [(&str, &str, &str, i64, i64, i64, f64); 4] = [
        ("fx-usage-a", "claude-code", "claude-sonnet-5-5", 22_000, 900, 15_600, 0.0),
        ("fx-usage-b", "codex", "gpt-6-astra", 21_000, 700, 18_500, 0.0),
        ("fx-usage-c", "muse", "muse-spark-1.3", 20_000, 650, 8_000, 0.0),
        ("fx-usage-d", "claude-code", "claude-haiku-5-5", 4_500, 300, 540, 0.007),
    ];
    for n in 0..30_i64 {
        for (i, (session, provider, model, tin, tout, cache, cost)) in rows.iter().enumerate() {
            // Fewer turns on older days, none on some.
            let count = (6 - (n / 6) - i as i64).max(0);
            for k in 0..count {
                conn.execute(
                    "INSERT OR IGNORE INTO turn(session_id, turn_id, finished_at, model, tokens_in, tokens_out, cache_read, cost_usd, provider)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![session, format!("fx-{n}-{i}-{k}"), now - n * day - k * 600_000, model, tin, tout, cache, cost, provider],
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn turn(conn: &Connection, session: &str, id: &str, at: i64, provider: &str, model: &str, tin: i64, tout: i64, cache: i64, cost: f64) {
        conn.execute(
            "INSERT INTO turn(session_id, turn_id, finished_at, model, tokens_in, tokens_out, cache_read, cost_usd, provider)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![session, id, at, model, tin, tout, cache, cost, provider],
        )
        .unwrap();
    }

    #[test]
    fn the_rollup_sums_the_ledger_by_day_model_project_and_provider() {
        let conn = crate::db::open_memory();
        conn.execute_batch(
            "INSERT INTO session(provider_key, provider_session_id, id, project_id) VALUES ('codex', 'a', 's-a', 'p-web'), ('claude-code', 'b', 's-b', 'p-api');",
        )
        .unwrap();
        let day = 86_400_000;
        let now = 1_795_600_000_000; // 25 Nov 2026
        turn(&conn, "s-a", "t1", now, "codex", "gpt", 1000, 100, 800, 0.0);
        turn(&conn, "s-a", "t2", now - 60_000, "codex", "gpt", 500, 50, 0, 0.0);
        turn(&conn, "s-b", "t3", now - 3 * day, "claude-code", "sonnet", 200, 20, 600, 0.25);
        turn(&conn, "s-b", "t4", now - 40 * day, "claude-code", "sonnet", 999, 9, 0, 1.0);
        refresh(&conn, now).unwrap();
        let by_provider = totals(&conn, By::Provider, 7, now, &[]).unwrap();
        assert_eq!(by_provider.iter().map(|t| (t.key.as_str(), t.turns)).collect::<Vec<_>>(), vec![("codex", 2), ("claude-code", 1)]);
        assert_eq!(by_provider[0].tokens_in, 1500);
        let by_project = totals(&conn, By::Project, 90, now, &[]).unwrap();
        let api = by_project.iter().find(|t| t.key == "p-api").unwrap();
        assert_eq!((api.turns, api.cost_usd, api.estimate_usd), (2, 0.0, 1.25), "90 days reach the 40-day-old turn; with no billing mode, a cost is an estimate");
        assert_eq!(totals(&conn, By::Day, 7, now, &[]).unwrap().len(), 2, "two days with turns in the last week");
        assert_eq!(totals(&conn, By::Model, 30, now, &[]).unwrap()[0].key, "gpt");
        // A later turn today lands on refresh; older days are not rebuilt.
        turn(&conn, "s-a", "t5", now + 1_000, "codex", "gpt", 10, 1, 0, 0.0);
        refresh(&conn, now + 1_000).unwrap();
        assert_eq!(totals(&conn, By::Provider, 7, now, &[]).unwrap()[0].turns, 3);
        assert_eq!(Totals { key: String::new(), turns: 1, tokens_in: 200, tokens_out: 0, cache_read: 600, cost_usd: 0.0, estimate_usd: 0.0, unpriced_turns: 0, missing_costs: 0 }.cache_pct(), 100);
        assert_eq!(by_provider[0].cache_pct(), 53);
    }

    /// Muse's ledger row carries one cached count in both columns;
    /// it counts once.
    #[test]
    fn cached_input_kept_in_both_columns_counts_once() {
        let conn = crate::db::open_memory();
        conn.execute_batch(
            "INSERT INTO session(provider_key, provider_session_id, id) VALUES ('muse', 'm', 's-m'), ('codex', 'c', 's-c');
             INSERT INTO turn(session_id, turn_id, finished_at, model, tokens_in, tokens_out, cache_read, cached_tokens, provider) VALUES
                ('s-m', 't1', 1795600000000, 'muse-spark', 1000, 10, 600, 600, 'muse'),
                ('s-c', 't2', 1795600000000, 'gpt', 1000, 10, NULL, 900, 'codex');",
        )
        .unwrap();
        let now = 1_795_600_000_000;
        refresh(&conn, now).unwrap();
        let mut shares: Vec<_> = totals(&conn, By::Provider, 7, now, &[]).unwrap().iter().map(|t| (t.key.clone(), t.cache_pct())).collect();
        shares.sort();
        assert_eq!(shares, [("codex".to_owned(), 90), ("muse".to_owned(), 60)]);
        assert_eq!(totals(&conn, By::Day, 7, now, &[]).unwrap()[0].cache_pct(), 75);
    }

    /// docs/90 9.5: a cost is billed only when the turn's login
    /// paid per token; a subscription's reported cost is an estimate at API
    /// prices; a turn on its provider's default model with no model named
    /// rolls up as that provider's default, never as an empty key.
    #[test]
    fn a_subscription_cost_is_an_estimate_and_a_key_cost_is_billed() {
        let conn = crate::db::open_memory();
        conn.execute_batch(
            "INSERT INTO session(provider_key, provider_session_id, id) VALUES ('claude-code', 'b', 's-b'), ('muse', 'm', 's-m');",
        )
        .unwrap();
        let now = 1_795_600_000_000;
        for (id, billing, cost) in [("t1", Some("subscription"), 5.55), ("t2", Some("perToken"), 0.40), ("t3", None, 0.10)] {
            conn.execute(
                "INSERT INTO turn(session_id, turn_id, finished_at, model, tokens_in, tokens_out, cost_usd, provider, billing)
                 VALUES ('s-b', ?1, ?2, 'claude-opus-5', 10, 1, ?3, 'claude-code', ?4)",
                params![id, now, cost, billing],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO turn(session_id, turn_id, finished_at, model, tokens_in, tokens_out, provider)
             VALUES ('s-m', 'm1', ?1, '', 10, 1, 'muse')",
            params![now],
        )
        .unwrap();
        refresh(&conn, now).unwrap();
        let by_model = totals(&conn, By::Model, 7, now, &[]).unwrap();
        let opus = by_model.iter().find(|t| t.key == "claude-opus-5").unwrap();
        assert!((opus.cost_usd - 0.40).abs() < 1e-9, "only the API-key turn is billed: {}", opus.cost_usd);
        assert!((opus.estimate_usd - 5.65).abs() < 1e-9, "the subscription's and the unknown turn's are estimates: {}", opus.estimate_usd);
        assert!(by_model.iter().any(|t| t.key == "muse:default"), "{by_model:?}");
        assert!(!by_model.iter().any(|t| t.key.is_empty()));
    }

    /// A-056: a pay-as-you-go Muse turn reports no cost; its row counts
    /// it as billed at an unreported amount, and a provider on a
    /// subscription counts none.
    #[test]
    fn a_per_token_turn_with_no_cost_is_unpriced_not_included() {
        let conn = crate::db::open_memory();
        conn.execute_batch("INSERT INTO session(provider_key, provider_session_id, id) VALUES ('muse', 'm', 's-m'), ('codex', 'c', 's-c');").unwrap();
        let now = 1_795_600_000_000;
        turn(&conn, "s-m", "m1", now, "muse", "muse-spark-1.3", 1000, 10, 0, 0.0);
        turn(&conn, "s-m", "m2", now, "muse", "muse-spark-1.3", 1000, 10, 0, 0.0);
        turn(&conn, "s-c", "c1", now, "codex", "gpt", 1000, 10, 0, 0.0);
        refresh(&conn, now).unwrap();
        let by_provider = totals(&conn, By::Provider, 7, now, &["muse"]).unwrap();
        let unpriced = |key: &str| by_provider.iter().find(|t| t.key == key).unwrap().unpriced_turns;
        assert_eq!((unpriced("muse"), unpriced("codex")), (2, 0));
        assert_eq!(totals(&conn, By::Day, 7, now, &["muse"]).unwrap()[0].unpriced_turns, 2, "a day mixing providers counts only Muse's");
        assert_eq!(totals(&conn, By::Provider, 7, now, &[]).unwrap().iter().map(|t| t.unpriced_turns).sum::<i64>(), 0);
    }

    #[test]
    fn pricing_history_keeps_compaction_spend_out_of_the_turn_count() {
        let conn = crate::db::open_memory();
        let now = 1_795_600_000_000;
        for (id, cost) in [("one", 0.0), ("pack", 0.45)] {
            let meta = aui_protocol::TurnMeta { cost_usd: cost, ..Default::default() };
            let row = crate::usage::row_from_finished("session", "v", id, now, &meta)
                .with_provider("codex").with_billing(provider::BillingMode::PerToken);
            let row = if id == "pack" { row.as_compaction() } else { row };
            assert!(crate::usage::record_turn(&conn, &row).unwrap());
        }
        refresh(&conn, now).unwrap();
        let uuid = crate::db::sessions::exact_row(&conn, "codex", "session").unwrap().unwrap();
        let workers = sessions_totals(&conn, &[uuid]).unwrap();
        let day = totals(&conn, By::Day, 7, now, &[]).unwrap().remove(0);
        assert_eq!((workers.cost_usd, day.cost_usd), (0.45, 0.45));
        assert_eq!((workers.turns, day.turns), (1, 1));
        assert_eq!((workers.unpriced_turns, day.unpriced_turns), (1, 1));
    }

    #[test]
    fn pricing_history_workers_distinguish_null_from_reported_zero() {
        let conn = crate::db::open_memory();
        let now = 1_795_600_000_000;
        for (provider, cost, missing) in [("codex", 0.0, 1), ("claude-code", 0.0, 0), ("codex", 0.003, 0)] {
            let session = format!("s-{provider}-{cost}");
            let meta = aui_protocol::TurnMeta { cost_usd: cost, ..Default::default() };
            let row = crate::usage::row_from_finished(&session, "v", "one", now, &meta)
                .with_provider(provider).with_billing(provider::BillingMode::PerToken);
            assert!(crate::usage::record_turn(&conn, &row).unwrap());
            let uuid = crate::db::sessions::exact_row(&conn, provider, &session).unwrap().unwrap();
            assert_eq!(sessions_totals(&conn, &[uuid]).unwrap().unpriced_turns, missing, "{provider} {cost}");
        }
        refresh(&conn, now).unwrap();
        let day = totals(&conn, By::Day, 7, now, &["codex", "claude-code"]).unwrap().remove(0);
        assert_eq!((day.turns, day.cost_usd, day.unpriced_turns), (3, 0.003, 1));
    }

    #[test]
    fn pricing_history_upgrade_rebuilds_previously_cached_days() {
        let mut conn = crate::db::open_memory();
        let now = 1_795_600_000_000;
        let earlier = now - 10 * 86_400_000;
        conn.execute_batch("INSERT INTO session(provider_key, provider_session_id, id) VALUES ('codex','c','s')").unwrap();
        turn(&conn, "s", "one", earlier, "codex", "m", 10, 0, 0, 0.0);
        conn.execute_batch("UPDATE turn SET billing='perToken', cost_usd=NULL").unwrap();
        conn.execute("INSERT INTO usage_daily(day, provider, model, project, turns, tokens_in, tokens_out, cache_read, cost_usd)
                      VALUES (?1,'codex','m','',1,10,0,0,0)", [day_of(earlier)]).unwrap();
        crate::db::schema::before_usage_prices(&conn);
        conn.pragma_update(None, "user_version", 17).unwrap();
        crate::db::schema::migrate(&mut conn).unwrap();
        refresh(&conn, now).unwrap();
        let row = totals(&conn, By::Day, 30, now, &[]).unwrap().remove(0);
        assert_eq!((row.turns, row.tokens_in, row.unpriced_turns), (1, 10, 1));
    }

    #[test]
    fn workers_spend_counts_a_single_exact_row_even_across_retries() {
        use crate::tasks::{sample, PastWorker, Status};
        let conn = crate::db::open_memory();
        for (provider, tokens) in [("codex", 23), ("claude-code", 91)] {
            let meta = aui_protocol::TurnMeta { tokens_in: tokens, tokens_out: 2, ..Default::default() };
            let row = crate::usage::row_from_finished("x", "v", "one", 1, &meta).with_provider(provider);
            assert!(crate::usage::record_turn(&conn, &row).unwrap());
        }
        let mut task = sample("t", Status::Failed);
        task.worker_session = Some("x".into());
        let total = |t: &crate::tasks::Task| worker_totals(&conn, std::slice::from_ref(t)).unwrap();
        assert_eq!((total(&task).turns, total(&task).tokens_in), (1, 23));
        task.retry(2).unwrap();
        task.provider = "claude-code".into();
        task.past_workers.push(PastWorker::Legacy("x".into()));
        assert_eq!((total(&task).turns, total(&task).tokens_in), (1, 23), "never guess an ambiguous legacy id");
        task.worker_session = Some("x".into());
        let sum = worker_totals(&conn, &[task.clone(), task]).unwrap();
        assert_eq!((sum.turns, sum.tokens_in), (2, 114));
    }

    /// 8.2: a lead's workers together — tokens summed, a per-token cost
    /// billed, a subscription's an estimate, a per-token turn with no cost
    /// unpriced; a session outside the list and an unfinished turn count
    /// for nothing.
    #[test]
    fn workers_add_up_across_their_sessions() {
        let conn = crate::db::open_memory();
        conn.execute_batch(
            "INSERT INTO session(provider_key, provider_session_id, id) VALUES ('codex', 'a', 'w-a'), ('claude-code', 'b', 'w-b'), ('codex', 'c', 'other');",
        )
        .unwrap();
        let now: i64 = 1_795_600_000_000;
        for (session, id, billing, cost, at) in [
            ("w-a", "a1", Some("perToken"), 0.40, Some(now)),
            ("w-a", "a2", Some("perToken"), 0.0, Some(now)),
            ("w-b", "b1", Some("subscription"), 1.25, Some(now)),
            ("w-b", "b2", Some("subscription"), 9.0, None),
            ("other", "o1", Some("perToken"), 7.0, Some(now)),
        ] {
            conn.execute(
                "INSERT INTO turn(session_id, turn_id, finished_at, model, tokens_in, tokens_out, cost_usd, provider, billing)
                 VALUES (?1, ?2, ?3, 'm', 1000, 100, ?4, 'p', ?5)",
                params![session, id, at, cost, billing],
            )
            .unwrap();
        }
        let sum = sessions_totals(&conn, &["w-a".into(), "w-b".into()]).unwrap();
        assert_eq!((sum.turns, sum.tokens_in, sum.tokens_out, sum.unpriced_turns), (3, 3000, 300, 1));
        assert!((sum.cost_usd - 0.40).abs() < 1e-9 && (sum.estimate_usd - 1.25).abs() < 1e-9, "{sum:?}");
        assert_eq!(sessions_totals(&conn, &[]).unwrap().turns, 0);
    }
}
