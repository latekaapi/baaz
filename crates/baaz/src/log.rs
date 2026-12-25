//! The root render counter behind `BAAZ_TRACE=1` ([`note_root_render`]):
//! it reads the aui motion crate's frame requests, so it lives with the
//! window. Every other log, trace and breadcrumb is [`baaz_core::log`],
//! re-exported here so `crate::log::…` names both.

pub use baaz_core::log::*;

/// Root renders counted for [`note_root_render`]'s once-every-two-seconds
/// line, and when the window they count started.
static RENDER_WINDOW: std::sync::Mutex<Option<RenderWindow>> = std::sync::Mutex::new(None);

/// The root renders of one two-second window.
struct RenderWindow {
    start: std::time::Instant,
    last: std::time::Instant,
    count: u64,
    /// The longest time between two of them: a spinner that stutters.
    gap: std::time::Duration,
}

/// Count one root render; behind `BAAZ_TRACE=1`, print how many happened in
/// each two seconds that had any, and the longest wait between two
/// (`baaz-perf renders=N/2s gap_ms=M`), then which call
/// sites asked for frames meanwhile (`baaz-perf frames=N by file:line=n …`,
/// from `aui_motion::frames`). No line means none: a window at rest should
/// print nothing at all.
pub fn note_root_render() {
    if !trace_enabled() {
        return;
    }
    let Ok(mut slot) = RENDER_WINDOW.lock() else { return };
    let now = std::time::Instant::now();
    match slot.as_mut() {
        Some(window) if now.duration_since(window.start) < std::time::Duration::from_secs(2) => {
            window.count += 1;
            window.gap = window.gap.max(now.duration_since(window.last));
            window.last = now;
        }
        Some(window) => {
            eprintln!("baaz-perf renders={}/2s gap_ms={}", window.count, window.gap.max(now.duration_since(window.last)).as_millis());
            // Who asked for those frames, by call site (aui-motion's
            // counter): a window that should be at rest names its culprit.
            if let Some(by) = aui_motion::frames::summary(&aui_motion::frames::take(), 5) {
                eprintln!("baaz-perf frames={by}");
            }
            *window = RenderWindow { start: now, last: now, count: 1, gap: std::time::Duration::ZERO };
        }
        None => *slot = Some(RenderWindow { start: now, last: now, count: 1, gap: std::time::Duration::ZERO }),
    }
}

