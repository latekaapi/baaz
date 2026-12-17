//! When the Mac pushes to its phones (spec §5.1): the same moves the
//! Mac's own notifications report ([`crate::attention::transitions`]), with the
//! bridge's own last look, to every paired phone that is not muted and
//! sent a push subscription — and only while the person is away from the
//! Mac (Baaz not in front, or no input for two minutes).
//!
//! The payload names no provider; with "hide details" it names neither
//! the session nor the command ([`baaz_remote::notify`]).

use std::collections::HashMap;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine as _;
use baaz_remote::notify::{notification, push_frame, Event, Notification};
use baaz_remote::push::{encrypt, Subscription};
use baaz_remote::wire::{Ask, PushSub};

use crate::attention::{transitions, NotifyPrefs};
use crate::sidebar::{SessionEntry, SessionState};

/// No input for this long: the person has stepped away even with Baaz in front.
pub(crate) const AWAY_AFTER: Duration = Duration::from_secs(120);

/// One phone that may get pushes.
#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub pair_id: String,
    pub muted: bool,
    pub sub: Option<PushSub>,
}

/// A notification for one phone, not yet encrypted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Outgoing {
    pub pair_id: String,
    pub endpoint: String,
    pub notification: Notification,
}

/// Whether the person is at the Mac: Baaz in front and input in the last two minutes.
pub(crate) fn person_at_mac(app_active: bool, idle: Duration) -> bool {
    app_active && idle < AWAY_AFTER
}

/// What the bridge decides on one look.
pub(crate) struct Decision {
    /// The next look's "before".
    pub states: HashMap<String, SessionState>,
    pub out: Vec<Outgoing>,
}

/// Compares `rows` with the bridge's last look and says what to push.
/// The look always advances, so a move made while the person was at the
/// Mac is not pushed later.
pub(crate) fn decide<'a>(
    before: &HashMap<String, SessionState>,
    rows: impl IntoIterator<Item = &'a SessionEntry>,
    at_mac: bool,
    hide_details: bool,
    mac_id: &str,
    targets: &[Target],
    ask_of: impl Fn(&str) -> Option<Ask>,
) -> Decision {
    let prefs = NotifyPrefs { needs_you: true, done: true, failed: true, ..NotifyPrefs::default() };
    let look = transitions(before, rows, None, false, prefs);
    let mut out = Vec::new();
    if !at_mac {
        for post in &look.posts {
            let Some(state) = look.states.get(&post.session_id) else { continue };
            let ask = matches!(state, SessionState::NeedsYou(_)).then(|| ask_of(&post.session_id)).flatten();
            let event = match state {
                SessionState::NeedsYou(_) => Event::NeedsYou(ask.as_ref()),
                SessionState::Failed => Event::Failed,
                _ => Event::Finished,
            };
            for target in targets.iter().filter(|t| !t.muted) {
                let Some(sub) = &target.sub else { continue };
                out.push(Outgoing {
                    pair_id: target.pair_id.clone(),
                    endpoint: sub.endpoint.clone(),
                    notification: notification(mac_id, &target.pair_id, &post.session_id, &post.title, event, hide_details),
                });
            }
        }
    }
    Decision { states: look.states, out }
}

/// The relay's `push` frame for `out`, encrypted to the phone's
/// subscription; `None` when the subscription is unusable.
pub(crate) fn sealed(out: &Outgoing, sub: &PushSub) -> Option<String> {
    let subscription = Subscription { p256dh: B64.decode(sub.p256dh.trim_end_matches('=')).ok()?, auth: B64.decode(sub.auth.trim_end_matches('=')).ok()? };
    let plain = serde_json::to_vec(&out.notification).ok()?;
    let body = encrypt(&subscription, &plain).ok()?;
    Some(push_frame(&out.pair_id, &out.endpoint, &out.notification.sid, &body))
}

/// Seconds since the last keyboard or mouse input anywhere on the Mac.
pub(crate) fn idle() -> Duration {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
    }
    // kCGEventSourceStateHIDSystemState, kCGAnyInputEventType.
    // SAFETY: a pure query with no pointers.
    let seconds = unsafe { CGEventSourceSecondsSinceLastEventType(1, u32::MAX) };
    Duration::try_from_secs_f64(seconds).unwrap_or(Duration::ZERO)
}

#[cfg(test)]
#[path = "push_tests.rs"]
mod tests;
