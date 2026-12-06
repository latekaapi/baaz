//! One clock for everything a capture can see.
//!
//! Relative labels ("now", "2m") and elapsed rows read a clock, and two runs
//! taken seconds apart quantise differently — that is most of the
//! run-to-run capture drift. Every `Local::now()` / `Instant::now()` that
//! feeds a label or elapsed text goes through here; under the runtime's
//! frozen clock ([`crate::runtime::Clock::Frozen`], every capture) the clocks
//! freeze so a capture is byte-identical run to run. Deadline and scheduling callers keep a real clock.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};

/// Whether the run's clock is frozen ([`crate::runtime::clock`]).
fn frozen() -> bool {
    crate::runtime::clock().is_frozen()
}

/// The frozen monotonic instant, captured on first use under a frozen clock.
fn frozen_instant() -> Instant {
    static FROZEN: OnceLock<Instant> = OnceLock::new();
    *FROZEN.get_or_init(Instant::now)
}

/// `Instant::now()`, frozen under a frozen clock.
///
/// The same value comes back every call, so an elapsed duration derived
/// through [`elapsed_since`] is exactly zero: a "Working…" row shows no
/// elapsed cell and a countdown shows its full duration, on every run.
pub fn now_instant() -> Instant {
    if frozen() {
        frozen_instant()
    } else {
        Instant::now()
    }
}

/// How long since `earlier`, where `earlier` came from [`now_instant`].
///
/// Zero under a frozen clock, wall time otherwise.
pub fn elapsed_since(earlier: Instant) -> Duration {
    now_instant().duration_since(earlier)
}

/// The frozen wall clock, captured on first use under a frozen clock.
fn frozen_local() -> DateTime<Local> {
    static FROZEN: OnceLock<DateTime<Local>> = OnceLock::new();
    *FROZEN.get_or_init(Local::now)
}

/// `Local::now()`, frozen under a frozen clock.
///
/// Callers that label data (the sidebar) do not use this directly: they take
/// the newest timestamp in the data as "now" (see
/// [`crate::sidebar::grouping_now`]), so the newest row reads "now" however old
/// the fixture is. This is the fallback for rows with no data behind them.
pub fn now_local() -> DateTime<Local> {
    if frozen() {
        frozen_local()
    } else {
        Local::now()
    }
}

/// "Now" for a capture, in ms since the epoch: 2026-09-09T09:00:00Z, the day
/// the fixtures are written in. A capture's History page and its seeded visits
/// read this instead of the wall clock, so a heading ("Today", "Monday, 7
/// September") reads the same on every day the capture is taken.
pub const FROZEN_EPOCH_MS: u64 = 1_788_944_400_000;

/// Wall time as Unix milliseconds, for deadlines and readings tied to real
/// filesystem timestamps.
pub fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Unix milliseconds for data and its labels. Captures start at a fixed
/// epoch and advance one millisecond per call so stamps still sort.
pub fn now_ms() -> u64 {
    static TICK: AtomicU64 = AtomicU64::new(0);
    if frozen() {
        ms_at(true, 0, TICK.fetch_add(1, Ordering::Relaxed))
    } else {
        ms_at(false, wall_ms(), 0)
    }
}

/// Unix seconds on the process clock.
pub fn unix_secs() -> u64 {
    now_ms() / 1_000
}

/// Unix seconds for filesystem expiry and retry scheduling.
pub fn wall_secs() -> u64 {
    wall_ms() / 1_000
}

/// [`now_ms`]'s choice, pure: the wall reading, or the frozen epoch `tick` ms in.
fn ms_at(frozen: bool, wall_ms: u64, tick: u64) -> u64 {
    if frozen {
        FROZEN_EPOCH_MS + tick
    } else {
        wall_ms
    }
}

/// The existing relative-time copy for each surface.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AgeStyle {
    /// Full unit names, yesterday, then a calendar date.
    Transcript,
    /// Minutes, today, yesterday, then day and week groups.
    History,
    /// Abbreviated minutes, hours and days with a space before the unit.
    Tabs,
    /// Abbreviated units without a space, showing hours through 47.
    Usage,
}

/// Format a timestamp relative to an explicit clock, both in milliseconds.
pub fn relative_time(then: u64, now: u64, style: AgeStyle) -> String {
    use AgeStyle::*;
    let minutes = now.saturating_sub(then) / 60_000;
    let hours = minutes / 60;
    let days = hours / 24;
    let full_unit = |value, unit| {
        let plural = if value == 1 { "" } else { "s" };
        format!("{value} {unit}{plural} ago")
    };
    if minutes == 0 {
        return "just now".into();
    }
    if hours == 0 {
        return match style {
            Transcript => full_unit(minutes, "minute"),
            Usage => format!("{minutes}m ago"),
            History | Tabs => format!("{minutes} min ago"),
        };
    }
    match style {
        History => match days {
            0 => "today".into(),
            1 => "yesterday".into(),
            2..=6 => full_unit(days, "day"),
            7..=13 => "last week".into(),
            _ => full_unit(days / 7, "week"),
        },
        Tabs if days == 0 => format!("{hours} h ago"),
        Tabs => format!("{days} d ago"),
        Usage if days < 2 => format!("{hours}h ago"),
        Usage => format!("{days}d ago"),
        Transcript if days == 0 => full_unit(hours, "hour"),
        Transcript if days == 1 => "yesterday".into(),
        Transcript => {
            use chrono::{Datelike, TimeZone};
            let then = Local.timestamp_millis_opt(then as i64).single();
            let now = Local.timestamp_millis_opt(now as i64).single();
            match (then, now) {
                (Some(then), Some(now)) if then.year() == now.year() => then.format("%b %-d").to_string(),
                (Some(then), Some(_)) => then.format("%b %-d, %Y").to_string(),
                _ => "older".into(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frozen_run_never_reads_the_wall_for_ms() {
        // Two different wall days, one answer: that is the History baseline fix.
        assert_eq!(ms_at(true, 1_700_000_000_000, 3), FROZEN_EPOCH_MS + 3);
        assert_eq!(ms_at(true, 1_900_000_000_000, 3), FROZEN_EPOCH_MS + 3);
        assert_eq!(ms_at(false, 1_700_000_000_000, 3), 1_700_000_000_000);
    }

    #[test]
    fn now_ms_never_runs_backwards() {
        let a = now_ms();
        let b = now_ms();
        assert!(b >= a || !frozen(), "frozen reads tick forwards: {a} then {b}");
    }

    #[test]
    fn a_frozen_instant_never_advances_within_a_process() {
        // On the wall clock this could flake; only assert the helper's own
        // contract: `elapsed_since(now)` is zero when the two reads agree,
        // which they always do under a frozen clock.
        if frozen() {
            assert_eq!(elapsed_since(now_instant()), Duration::ZERO);
        }
    }
}
