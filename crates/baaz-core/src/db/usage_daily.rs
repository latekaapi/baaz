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
    // Cached input is cache_read on Claude Code, cached_tokens on Codex, and
    // the same number in both on Muse: the larger counts, never the sum
    //.
    conn.execute(
        "INSERT INTO usage_daily(day, provider, model, project, turns, tokens_in, tokens_out, cache_read, cost_usd, estimate_usd)
         SELECT date(t.finished_at / 1000, 'unixepoch', 'localtime') AS day,
                COALESCE(NULLIF(t.provider, ''), s.provider_key, '') AS provider,
                COALESCE(NULLIF(t.model, ''), COALESCE(NULLIF(t.provider, ''), s.provider_key, '') || ?2) AS model,
                COALESCE(s.project_id, '') AS project,
                COUNT(*), COALESCE(SUM(t.tokens_in), 0), COALESCE(SUM(t.tokens_out), 0),
                COALESCE(SUM(MAX(COALESCE(t.cache_read, 0), COALESCE(t.cached_tokens, 0))), 0),
                COALESCE(SUM(CASE WHEN t.billing = ?3 THEN t.cost_usd ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN COALESCE(t.billing, '') <> ?3 THEN t.cost_usd ELSE 0 END), 0)
         FROM turn t LEFT JOIN session s ON s.id = t.session_id
         WHERE t.role = 'assistant' AND t.finished_at IS NOT NULL
           AND date(t.finished_at / 1000, 'unixepoch', 'localtime') >= ?1
         GROUP BY 1, 2, 3, 4",
        params![from, DEFAULT_MODEL_SUFFIX, provider::BillingMode::PerToken.as_str()],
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
}

impl Totals {
    /// Cached input as a share of all input, 0–100.
    pub fn cache_pct(&self) -> u32 {
        let all = self.tokens_in.max(self.cache_read).max(1);
        ((self.cache_read as f64 / all as f64) * 100.0).round().min(100.0) as u32
    }
}

/// The last `days` days (today included) split `by`, largest first (newest
/// first for days). `per_token` names the providers (by key) whose login
/// pays per token now: their rows that reported no cost count as
/// [`Totals::unpriced_turns`].
pub fn totals(conn: &Connection, by: By, days: u32, now: i64, per_token: &[&str]) -> rusqlite::Result<Vec<Totals>> {
    let from = day_of(now - (days.saturating_sub(1) as i64) * 86_400_000);
    let (key, order) = match by {
        By::Day => ("day", "day DESC"),
        By::Model => ("model", "SUM(tokens_in + tokens_out) DESC"),
        By::Project => ("project", "SUM(tokens_in + tokens_out) DESC"),
        By::Provider => ("provider", "SUM(tokens_in + tokens_out) DESC"),
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT {key}, SUM(turns), SUM(tokens_in), SUM(tokens_out), SUM(cache_read), SUM(cost_usd), SUM(estimate_usd),
                SUM(CASE WHEN instr(?2, ',' || provider || ',') > 0 AND cost_usd < 0.005 THEN turns ELSE 0 END)
         FROM usage_daily WHERE day >= ?1 GROUP BY {key} ORDER BY {order}"
    ))?;
    let per_token = format!(",{},", per_token.join(","));
    let rows = stmt.query_map(params![from, per_token], |row| {
        Ok(Totals {
            key: row.get(0)?,
            turns: row.get(1)?,
            tokens_in: row.get(2)?,
            tokens_out: row.get(3)?,
            cache_read: row.get(4)?,
            cost_usd: row.get(5)?,
            estimate_usd: row.get(6)?,
            unpriced_turns: row.get(7)?,
        })
    })?;
    rows.collect()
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
    let mut sum = Totals { key: String::new(), turns: 0, tokens_in: 0, tokens_out: 0, cache_read: 0, cost_usd: 0.0, estimate_usd: 0.0, unpriced_turns: 0 };
    let per_token = provider::BillingMode::PerToken.as_str();
    let mut stmt = conn.prepare_cached(
        "SELECT COUNT(*), COALESCE(SUM(tokens_in), 0), COALESCE(SUM(tokens_out), 0),
                COALESCE(SUM(MAX(COALESCE(cache_read, 0), COALESCE(cached_tokens, 0))), 0),
                COALESCE(SUM(CASE WHEN billing = ?2 THEN cost_usd ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN COALESCE(billing, '') <> ?2 THEN cost_usd ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN billing = ?2 AND cost_usd < 0.005 THEN 1 ELSE 0 END), 0)
         FROM turn WHERE session_id = ?1 AND role = 'assistant' AND finished_at IS NOT NULL",
    )?;
    for session in sessions {
        let one = stmt.query_row(params![session, per_token], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?, row.get::<_, f64>(4)?, row.get::<_, f64>(5)?, row.get::<_, i64>(6)?))
        })?;
        sum.turns += one.0;
        sum.tokens_in += one.1;
        sum.tokens_out += one.2;
        sum.cache_read += one.3;
        sum.cost_usd += one.4;
        sum.estimate_usd += one.5;
        sum.unpriced_turns += one.6;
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
        assert_eq!(Totals { key: String::new(), turns: 1, tokens_in: 200, tokens_out: 0, cache_read: 600, cost_usd: 0.0, estimate_usd: 0.0, unpriced_turns: 0 }.cache_pct(), 100);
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
