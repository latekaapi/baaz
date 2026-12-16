//! What Settings › Devices keeps between frames (the page draws it in
//! `settings/devices.rs`), and the words and pictures it shows.

use gpui::{Entity, Subscription, Task};
use gpui_kit::base::input::TextareaState;

/// The page's own state.
#[derive(Default)]
pub(crate) struct DevicesUi {
    /// The relay's fields while they are being edited.
    pub(crate) relay_edit: Option<RelayEdit>,
    /// What stopped the last Save of the relay, in the page's words.
    pub(crate) relay_error: Option<String>,
    /// The phone whose Remove was pressed once: a second press removes.
    pub(crate) remove_armed: Option<String>,
    /// The page redraws when the bridge moves.
    pub(crate) observed: Option<Subscription>,
    /// The countdown's once-a-second redraw while a link shows.
    pub(crate) tick: Option<Task<()>>,
}

/// The relay's three fields.
pub(crate) struct RelayEdit {
    pub(crate) relay: Entity<TextareaState>,
    pub(crate) app: Entity<TextareaState>,
    /// Write-only: what was kept is never shown again.
    pub(crate) secret: Entity<TextareaState>,
}

/// The QR code for `link`: its side in modules, and each module dark or
/// not, row by row. `None` when the link does not fit a code.
pub(crate) fn qr_modules(link: &str) -> Option<(usize, Vec<bool>)> {
    let code = qrcode::QrCode::new(link.as_bytes()).ok()?;
    let width = code.width();
    let dark = code.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect();
    Some((width, dark))
}

/// "Expires in 4:32" from the link's expiry and now (both unix ms).
pub(crate) fn expires_in(expires: u64, now: u64) -> String {
    let left = expires.saturating_sub(now) / 1000;
    if left == 0 {
        return "This code has expired.".to_owned();
    }
    format!("Expires in {}:{:02}", left / 60, left % 60)
}

/// A build hash as the phone's own screen shows it: the first 16
/// characters in groups of four.
pub(crate) fn short_build(hash: &str) -> String {
    let head: Vec<char> = hash.chars().take(16).collect();
    head.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
}

/// When a phone was last heard from, in words.
pub(crate) fn last_seen(at: u64, now: u64) -> String {
    if at == 0 {
        return "Not connected yet".to_owned();
    }
    let ago = now.saturating_sub(at) / 1000;
    match ago {
        0..=59 => "Last seen just now".to_owned(),
        60..=3599 => format!("Last seen {} min ago", ago / 60),
        3600..=86_399 => format!("Last seen {} h ago", ago / 3600),
        86_400..=172_799 => "Last seen yesterday".to_owned(),
        _ => format!("Last seen {} days ago", ago / 86_400),
    }
}

/// "Paired 12 Dec" from unix ms, in the Mac's time zone.
pub(crate) fn paired_on(at: u64) -> String {
    use chrono::TimeZone as _;
    chrono::Local.timestamp_millis_opt(at as i64).single().map_or_else(String::new, |t| format!("Paired {}", t.format("%-d %b %Y")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pairing_link_fits_a_code() {
        let link = format!("https://app.example/pair#{}", "x".repeat(300));
        let (width, dark) = qr_modules(&link).expect("a code");
        assert_eq!(dark.len(), width * width);
        assert!(dark.iter().any(|d| *d) && dark.iter().any(|d| !*d));
    }

    /// The Mac is held awake for the phone only when the person said so, a
    /// phone is paired and a session is busy; the offer shows after the
    /// first pairing until answered either way.
    #[test]
    fn keep_awake_needs_the_switch_a_phone_and_work() {
        use crate::remote::store::{PairMeta, RemoteFile};
        let phone = PairMeta { pair_id: "p".into(), ..PairMeta::default() };
        let mut file = RemoteFile::default();
        assert!(!file.offers_keep_awake(), "no phone yet: no offer");
        file.keep_awake = Some(true);
        assert!(!file.wants_awake(true), "no phone paired");
        file.pairs.push(phone);
        assert!(file.wants_awake(true));
        assert!(!file.wants_awake(false), "nothing busy");
        file.keep_awake = Some(false);
        assert!(!file.wants_awake(true), "turned off");
        assert!(!file.offers_keep_awake(), "answered: no offer");
        file.keep_awake = None;
        assert!(!file.wants_awake(true), "unanswered is off");
        assert!(file.offers_keep_awake(), "paired, unanswered: the offer shows");
    }

    #[test]
    fn words_for_time() {
        assert_eq!(expires_in(301_000, 0), "Expires in 5:01");
        assert_eq!(expires_in(0, 5), "This code has expired.");
        assert_eq!(last_seen(0, 9), "Not connected yet");
        assert_eq!(last_seen(1_000, 61_000), "Last seen 1 min ago");
        assert_eq!(last_seen(1, 90_000_000), "Last seen yesterday");
    }

    /// The Mac shows a phone's build as the phone's own screen does
    /// (`shortHash` in the phone app), so the two read the same.
    #[test]
    fn a_build_reads_as_on_the_phone() {
        assert_eq!(short_build("4f9a0c21b7e3d5aa99"), "4f9a 0c21 b7e3 d5aa");
        assert_eq!(short_build("abc"), "abc");
    }
}
