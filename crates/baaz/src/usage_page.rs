//! Settings › Usage, the app's half: the page's model from
//! the provider status service (each provider's limits, as the account
//! menu reads them) and from baaz.db's `usage_daily` roll-up (the table).
//!
//! Not keyed by session id: the roll-up is per day × provider × model ×
//! project.

use aui::screens::{UsageLimits, UsageLine, UsageRowState};
use baaz_core::db::usage_daily::{By, Totals};

use crate::dialogs::plural;
use crate::providers::ProviderId;

/// Days per range, in [`aui::screens::USAGE_RANGES`]' order.
pub(crate) const RANGE_DAYS: [u32; 3] = [7, 30, 90];

/// The split at `index`, in [`aui::screens::USAGE_SPLITS`]' order.
pub(crate) fn split_at(index: usize) -> By {
    match index {
        0 => By::Day,
        2 => By::Project,
        3 => By::Provider,
        _ => By::Model,
    }
}

/// `4.8M`, `640k`, `950`.
pub(crate) fn tokens_words(n: i64) -> String {
    match n {
        ..=999 => n.to_string(),
        1_000..=999_999 => format!("{}k", n / 1_000),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// The words for turns billed per token whose cost was never reported
/// (Muse's frames carry none, and Baaz has no Muse rates): A-056.
const NOT_REPORTED: &str = "billed \u{b7} amount not reported";

fn dollars(amount: f64) -> String {
    if amount < 0.005 { "< $0.01".into() } else { format!("${amount:.2}") }
}

fn estimate_words(amount: f64) -> String {
    let prefix = if amount < 0.005 { "" } else { "\u{2248} " };
    format!("{prefix}{} at API prices", dollars(amount))
}

/// An unknown billing mode cannot establish that a charge was included.
pub(crate) fn row_cost(t: &Totals) -> String {
    let words = cost_words(t.cost_usd, t.estimate_usd, t.unpriced_turns);
    if t.missing_costs == 0 || t.unpriced_turns > 0 {
        words
    } else if t.cost_usd > 0.0 || t.estimate_usd > 0.0 {
        format!("{words} \u{b7} more not reported")
    } else {
        "amount not reported".into()
    }
}

/// What a row cost: dollars billed (an API-key
/// login), an estimate at API prices (a subscription's reported cost —
/// nothing was billed per turn), both, or "included" on a plan that
/// reports no cost. `unpriced` turns were billed per token at an amount
/// nobody reported: a row with any reads "billed · amount not reported"
/// (beside any dollars it has), never "included" (A-056).
pub(crate) fn cost_words(billed: f64, estimate: f64, unpriced: i64) -> String {
    let known = match (billed > 0.0, estimate > 0.0) {
        (true, true) => format!("{} \u{b7} {}", dollars(billed), estimate_words(estimate)),
        (true, false) => dollars(billed),
        (false, true) => estimate_words(estimate),
        (false, false) if unpriced > 0 => return NOT_REPORTED.to_owned(),
        (false, false) => return "included".to_owned(),
    };
    if unpriced > 0 { format!("{known} \u{b7} more {NOT_REPORTED}") } else { known }
}

/// A model key as the table words it, named as the model menus name it: a
/// turn on its provider's default model that named none reads "<Provider>
/// default" (its own row).
fn model_words(key: &str) -> String {
    if let Some(provider) = key.strip_suffix(baaz_core::db::usage_daily::DEFAULT_MODEL_SUFFIX) {
        return match ProviderId::parse_known(provider) {
            Some(id) => format!("{} default", id.label()),
            None => "Unknown".to_owned(),
        };
    }
    match key.split_once('-') {
        Some(("gpt", rest)) => {
            let rest = crate::session::SessionRuntime::humanise_muse_model_id(rest);
            format!("GPT-{}", rest.replace(' ', "-"))
        }
        Some(("muse", _)) => crate::session::SessionRuntime::humanise_muse_model_id(key),
        _ => crate::transcript::footer_model_label(key),
    }
}

/// The local day the page is drawn on, by the app's clock.
pub(crate) fn today() -> chrono::NaiveDate {
    use chrono::TimeZone as _;
    chrono::Local.timestamp_millis_opt(baaz_core::clock::now_ms() as i64).single().map(|t| t.date_naive()).unwrap_or_default()
}

/// A day's key (`2026-12-04`) as the table words it: `Today`, `Yesterday`,
/// `Wed 2 Dec`.
pub(crate) fn day_words(key: &str, today: chrono::NaiveDate) -> String {
    match chrono::NaiveDate::parse_from_str(key, "%Y-%m-%d") {
        Ok(day) if day == today => "Today".to_owned(),
        Ok(day) if today.pred_opt() == Some(day) => "Yesterday".to_owned(),
        Ok(day) => day.format("%a %-d %b").to_string(),
        Err(_) => key.to_owned(),
    }
}

/// A row's name in the split it is in; `projects` maps project ids.
/// An empty key is a ledger row from before that column was kept.
pub(crate) fn key_words(by: By, key: &str, today: chrono::NaiveDate, projects: &dyn Fn(&str) -> String) -> String {
    match by {
        _ if key.is_empty() => "Unknown".to_owned(),
        By::Day => day_words(key, today),
        By::Model => model_words(key),
        By::Project => projects(key),
        By::Provider => ProviderId::parse_known(key).map_or_else(|| key.to_owned(), |id| id.label().to_owned()),
    }
}

/// The table's rows; `names` words each key ([`key_words`]). A row whose
/// turns reported no tokens at all says so (A-058), never "0 tokens · 0%
/// cached", which read as turns that used nothing.
pub(crate) fn lines(totals: &[Totals], names: &dyn Fn(&str) -> String) -> Vec<UsageLine> {
    totals
        .iter()
        .map(|t| UsageLine {
            key: names(&t.key).into(),
            detail: if t.tokens_in + t.tokens_out == 0 && t.turns > 0 {
                format!("{} \u{b7} no tokens reported", plural(t.turns, "turn"))
            } else {
                format!("{} tokens \u{b7} {}% cached \u{b7} {}", tokens_words(t.tokens_in + t.tokens_out), t.cache_pct(), plural(t.turns, "turn"))
            }
            .into(),
            cost: row_cost(t).into(),
        })
        .collect()
}

/// The range's total, in one line: what was billed, and apart from it what
/// a subscription's turns would cost at API prices, and how many turns
/// were billed at an amount nobody reported (A-056).
pub(crate) fn total_line(totals: &[Totals], days: u32) -> String {
    let tokens: i64 = totals.iter().map(|t| t.tokens_in + t.tokens_out).sum();
    let turns: i64 = totals.iter().map(|t| t.turns).sum();
    let billed: f64 = totals.iter().map(|t| t.cost_usd).sum();
    let estimate: f64 = totals.iter().map(|t| t.estimate_usd).sum();
    let mut cost = String::new();
    if billed > 0.0 {
        cost.push_str(&format!(", {} billed", dollars(billed)));
    }
    if estimate > 0.0 {
        cost.push_str(&format!(", {}", estimate_words(estimate)));
    }
    if totals.iter().any(|t| t.missing_costs > t.unpriced_turns) {
        cost.push_str(", some costs not reported");
    }
    let unpriced: i64 = totals.iter().map(|t| t.unpriced_turns).sum();
    if unpriced > 0 {
        cost.push_str(&format!(", {} billed at an amount not reported", plural(unpriced, "turn")));
    }
    format!("{} tokens, {}{cost} in the last {days} days", tokens_words(tokens), plural(turns, "turn"))
}

/// The ledger split `by` over `days`, refreshed first; empty when baaz.db
/// cannot answer. Runs on baaz.db's writer thread. No current login
/// information is consulted when reading past charges.
pub(crate) fn totals(by: By, days: u32) -> Vec<Totals> {
    let now = baaz_core::clock::now_ms() as i64;
    crate::db::call(crate::db::path(), move |opened| {
        if let Err(why) = baaz_core::db::usage_daily::refresh(&opened.conn, now) {
            crate::baaz_log!("usage: the roll-up did not refresh ({why})");
        }
        baaz_core::db::usage_daily::totals(&opened.conn, by, days, now, &[]).unwrap_or_default()
    })
    .unwrap_or_default()
}

/// Each connected provider's limits, from the account menu's rows (docs/90
/// 9.5): a card for every connected provider — its windows, or with none
/// the row's own reason — and none for a provider that is not connected
/// (the Providers page speaks for those). `connected` is the connected
/// providers' marks.
pub(crate) fn limits(rows: Vec<aui::screens::UsageRowData>, connected: &[aui_icons::Provider]) -> Vec<UsageLimits> {
    rows.into_iter()
        .filter_map(|row| {
            let (windows, as_of, note) = match row.state {
                UsageRowState::Windows(windows, as_of) if !windows.is_empty() => (windows, as_of, None),
                UsageRowState::Windows(_, as_of) => (Vec::new(), as_of, None),
                UsageRowState::Unavailable(reason) => (Vec::new(), None, Some(reason)),
            };
            if windows.is_empty() && !connected.contains(&row.provider) {
                return None;
            }
            Some(UsageLimits { provider: row.provider, plan: row.plan, windows, as_of, note })
        })
        .collect()
}

/// `usage-fixture` (captures): thirty days of fixture turns
/// in the capture's own baaz.db. Captures only (fails the step otherwise):
/// a real store keeps its own ledger.
#[cfg(feature = "probe")]
pub(crate) fn step_usage_fixture() -> crate::steps::StepResult {
    if !crate::runtime::captures() {
        return Err("usage-fixture writes fixture turns: captures only".into());
    }
    let now = baaz_core::clock::now_ms() as i64;
    crate::db::call(crate::db::path(), move |opened| baaz_core::db::usage_daily::insert_fixture(&opened.conn, now).map_err(|e| e.to_string()))
        .unwrap_or_else(|| Err("baaz.db did not answer".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(key: &str, tin: i64, tout: i64, cache: i64, turns: i64, cost: f64) -> Totals {
        Totals { key: key.into(), turns, tokens_in: tin, tokens_out: tout, cache_read: cache, cost_usd: cost, estimate_usd: 0.0, unpriced_turns: 0, missing_costs: 0 }
    }

    #[test]
    fn pricing_history_keeps_the_recorded_login_and_null_cost() {
        use baaz_core::db::{self, usage_daily};
        use provider::BillingMode::{PerToken, Subscription, Unknown};
        let now = 1_795_600_000_000;
        let cases = [("codex", PerToken, NOT_REPORTED), ("codex", Subscription, "included"), ("acp", Unknown, "amount not reported")];
        for (provider, mode, expected) in cases {
            let conn = db::open_memory();
            let row = crate::usage::row_from_finished("session", "v", "one", now, &Default::default())
                .with_provider(provider).with_billing(mode);
            assert!(crate::usage::record_turn(&conn, &row).unwrap());
            assert_eq!(db::turns::cost(&conn, "session", "one"), Some((None, "unknown".into())));
            usage_daily::refresh(&conn, now).unwrap();
            for rates in [&[][..], &[provider][..]] {
                let rows = usage_daily::totals(&conn, By::Provider, 7, now, rates).unwrap();
                assert_eq!(lines(&rows, &str::to_owned)[0].cost.as_ref(), expected, "{mode:?} with {rates:?}");
            }
        }
    }

    #[test]
    fn pricing_history_distinguishes_a_small_reported_charge_from_no_price() {
        assert_eq!(cost_words(0.003, 0.0, 0), "< $0.01");
        assert_eq!(cost_words(0.0, 0.003, 0), "< $0.01 at API prices");
    }

    #[test]
    fn single_turn_usage_total_matches_the_row() {
        let rows = [t("model", 800, 100, 0, 1, 0.25)];
        assert_eq!(total_line(&rows, 30), "900 tokens, 1 turn, $0.25 billed in the last 30 days");
        assert!(lines(&rows, &str::to_owned)[0].detail.ends_with("1 turn"));
        assert_eq!(total_line(&[], 7), "0 tokens, 0 turns in the last 7 days");
    }

    fn today() -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(2026, 12, 4).unwrap()
    }

    /// Each split names its rows as the rest of the app does, never
    /// by the ledger's keys.
    #[test]
    fn a_row_is_named_as_the_app_names_it() {
        let name = |by, key: &str| key_words(by, key, today(), &|id| id.to_owned());
        assert_eq!(name(By::Model, "gpt-6.2-sol"), "GPT-6.2-Sol");
        assert_eq!(name(By::Model, "claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(name(By::Model, "muse-spark-1.3"), "Muse Spark 1.3");
        assert_eq!(name(By::Model, "wonder"), "wonder");
        assert_eq!(name(By::Provider, "claude-code"), ProviderId::ClaudeCode.label());
        assert_eq!(name(By::Day, "2026-12-04"), "Today");
        assert_eq!(name(By::Day, "2026-12-03"), "Yesterday");
        assert_eq!(name(By::Day, "2026-12-01"), "Tue 1 Dec");
        assert_eq!(name(By::Project, ""), "Unknown");
    }

    #[test]
    fn the_table_words_tokens_cache_and_cost() {
        let rows = [t("p-web", 4_000_000, 800_000, 2_840_000, 212, 0.0), t("", 200_000, 10_000, 24_000, 1, 0.31)];
        let out = lines(&rows, &|id| key_words(By::Project, id, today(), &|id| if id == "p-web" { "acme-web".into() } else { id.into() }));
        assert_eq!(out[0].key.as_ref(), "acme-web");
        assert_eq!(out[0].detail.as_ref(), "4.8M tokens \u{b7} 71% cached \u{b7} 212 turns");
        assert_eq!(out[0].cost.as_ref(), "included");
        assert_eq!((out[1].key.as_ref(), out[1].cost.as_ref()), ("Unknown", "$0.31"));
        assert_eq!(out[1].detail.as_ref(), "210k tokens \u{b7} 12% cached \u{b7} 1 turn");
        assert_eq!(total_line(&rows, 30), "5.0M tokens, 213 turns, $0.31 billed in the last 30 days");
        assert_eq!(split_at(0), By::Day);
        assert_eq!(split_at(3), By::Provider);
    }

    /// A-058: a row of turns that reported no tokens (a title or summary
    /// side turn, or a provider that sent no count) read "0 tokens · 0%
    /// cached · 4 turns", as if the turns used nothing. It says the
    /// tokens went unreported instead.
    #[test]
    fn a_row_with_no_tokens_says_none_were_reported() {
        let out = lines(&[t("gpt-6.2-astra", 0, 0, 0, 4, 0.0)], &|id| id.to_owned());
        assert_eq!(out[0].detail.as_ref(), "4 turns \u{b7} no tokens reported");
    }

    /// docs/90 9.5: a subscription's reported cost reads as an
    /// estimate at API prices, never billed; an API-key login's is billed;
    /// a turn on Muse's default reads "Muse default", not "Unknown".
    #[test]
    fn a_subscription_reads_at_api_prices_and_a_key_reads_billed() {
        let mut sub = t("claude-opus-5", 8_000_000, 100_000, 0, 28, 0.0);
        sub.estimate_usd = 5.55;
        let key = t("claude-haiku-5", 100_000, 1_000, 0, 3, 0.33);
        let muse = t("muse:default", 1_200_000, 0, 0, 10, 0.0);
        let out = lines(&[sub.clone(), key.clone(), muse], &|id| key_words(By::Model, id, today(), &|id| id.into()));
        assert_eq!(out[0].cost.as_ref(), "\u{2248} $5.55 at API prices");
        assert_eq!(out[1].cost.as_ref(), "$0.33");
        assert_eq!(out[2].key.as_ref(), "Muse default");
        assert_eq!(out[2].cost.as_ref(), "included");
        assert_eq!(total_line(&[sub.clone()], 30), "8.1M tokens, 28 turns, \u{2248} $5.55 at API prices in the last 30 days");
        assert!(!total_line(&[sub.clone()], 30).contains("billed"));
        assert_eq!(total_line(&[sub, key], 30), "8.2M tokens, 31 turns, $0.33 billed, \u{2248} $5.55 at API prices in the last 30 days");
    }

    /// docs/90 9.5: every connected provider has a limits card — one with
    /// no reading carries its reason — and a provider that is not
    /// connected has none.
    #[test]
    fn a_connected_provider_with_no_reading_still_has_a_card() {
        use aui::screens::{UsageRowData, UsageWindow};
        use aui_icons::Provider;
        let rows = vec![
            UsageRowData::new(Provider::Claude, UsageRowState::Windows(vec![UsageWindow::new("5-hour", 0.5, "1h")], Some("2m ago".into()))),
            UsageRowData::new(Provider::Codex, UsageRowState::Unavailable("No reading yet".into())),
            UsageRowData::new(Provider::Muse, UsageRowState::Unavailable("Signed out".into())),
        ];
        let cards = limits(rows, &[Provider::Claude, Provider::Codex]);
        assert_eq!(cards.iter().map(|c| c.provider).collect::<Vec<_>>(), [Provider::Claude, Provider::Codex]);
        assert_eq!(cards[1].note.as_ref().map(|n| n.as_ref()), Some("No reading yet"));
        assert!(cards[1].windows.is_empty());
    }

    /// A-056: Muse frames carry no cost, so a pay-as-you-go Muse row is
    /// at 0 billed / 0 estimate; it reads billed at an unreported amount,
    /// never "included" — alone, beside dollars, and in the total.
    #[test]
    fn a_pay_as_you_go_row_with_no_cost_is_never_included() {
        let mut muse = t("muse-spark-1.3", 600_000, 8_000, 0, 5, 0.0);
        muse.unpriced_turns = 5;
        let out = lines(&[muse.clone()], &|id| key_words(By::Model, id, today(), &|id| id.into()));
        assert_eq!(out[0].cost.as_ref(), "billed \u{b7} amount not reported");
        assert_eq!(cost_words(0.33, 0.0, 2), "$0.33 \u{b7} more billed \u{b7} amount not reported");
        assert_eq!(total_line(&[muse], 7), "608k tokens, 5 turns, 5 turns billed at an amount not reported in the last 7 days");
        assert_eq!(cost_words(0.0, 0.0, 0), "included", "a plan that reports no cost is still included");
    }
}
