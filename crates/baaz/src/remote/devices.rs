//! What Settings › Devices keeps between frames (the page draws it in
//! `settings/devices.rs`), and the words and pictures it shows.

use gpui::Entity;
use gpui_kit::base::input::TextareaState;

/// Settings › Devices' own fields, kept by the bridge (which redraws the
/// page when they change: [`super::bridge::RemoteBridge::edit_form`]).
#[derive(Default)]
pub(crate) struct DevicesForm {
    /// The relay's fields while they are being edited.
    pub(crate) relay_edit: Option<RelayEdit>,
    /// What stopped the last Save of the relay, in the page's words.
    pub(crate) relay_error: Option<String>,
    /// The phone whose Remove was pressed once: a second press removes.
    pub(crate) remove_armed: Option<String>,
    /// Counts changes, so the bridge sees the form moved.
    pub(crate) epoch: u64,
}

/// The clock the Devices page reads: a capture's is frozen, so a countdown
/// and "last seen" read the same in every picture.
pub(crate) fn page_now() -> u64 {
    if crate::runtime::captures() {
        return CAPTURE_NOW;
    }
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// 1 Dec 2026, 10:00 UTC: a capture's "now".
const CAPTURE_NOW: u64 = 1_796_119_200_000;

/// `devices:<what>` (probe builds): put Settings › Devices in a state a
/// capture shows. `relay` sets a relay; `link` shows a pairing code (a
/// fixed link, two minutes in); `emoji` the four emoji; `phones` two
/// paired phones (one seen yesterday); `awake-off` answers the keep-awake
/// offer; `arm` presses the first phone's Remove once. Each returns `Err`
/// when it changed nothing.
#[cfg(feature = "probe")]
pub(crate) fn step_devices(rest: &str, cx: &mut gpui::App) -> crate::steps::StepResult {
    use super::bridge::{PairingShown, RemoteBridge};
    use super::store::PairMeta;
    let bridge = RemoteBridge::ensure(cx);
    let before = (bridge.read(cx).file().clone(), bridge.read(cx).pairing().cloned());
    let rest = rest.trim();
    // Live journeys, on a local relay: its enrollment secret comes from the
    // environment, as the sim Mac's does, and is never shown.
    if let Some(urls) = rest.strip_prefix("relay-at:") {
        let (relay, app) = urls.split_once(' ').ok_or("devices:relay-at:<relay> <phone app>")?;
        let enroll = std::env::var("BAAZ_RELAY_ENROLL").ok().filter(|s| !s.is_empty());
        return bridge.update(cx, |b, cx| b.set_relay(Some(relay.to_owned()), Some(app.to_owned()), enroll.as_deref(), cx));
    }
    if let Some(file) = rest.strip_prefix("pair:") {
        if *bridge.read(cx).status() != super::bridge::RelayStatus::Connected {
            return Err("devices:pair needs the relay connected".into());
        }
        let origin = bridge.read(cx).app_origin().ok_or("devices:pair needs the phone app's address")?;
        bridge.update(cx, |b, cx| b.start_pairing(&origin, cx))?;
        let Some(PairingShown::Link { url, .. }) = bridge.read(cx).pairing().cloned() else { return Err("no link".into()) };
        return std::fs::write(file, url).map_err(|e| e.to_string());
    }
    if rest == "remove" {
        // It unpairs a phone and drops its secrets: a journey's own, never the person's.
        if !baaz_core::runtime::scratch_state() {
            return Err("devices:remove runs only on a scratch BAAZ_STATE_DIR".into());
        }
        let first = bridge.read(cx).file().pairs.first().map(|p| p.pair_id.clone()).ok_or("devices:remove needs a paired phone")?;
        bridge.update(cx, |b, cx| b.remove_phone(&first, cx));
        return if bridge.read(cx).file().pairs.iter().any(|p| p.pair_id == first) { Err("devices:remove changed nothing".into()) } else { Ok(()) };
    }
    if rest == "confirm" {
        if !matches!(bridge.read(cx).pairing(), Some(PairingShown::Compare(_))) {
            return Err("devices:confirm needs the four emoji shown".into());
        }
        bridge.update(cx, |b, cx| b.confirm_pairing(true, cx));
        if matches!(bridge.read(cx).pairing(), Some(PairingShown::Compare(_))) {
            return Err("devices:confirm changed nothing".into());
        }
        return Ok(());
    }
    match rest {
        "relay" => bridge.update(cx, |b, cx| b.set_relay(Some("wss://relay.example.com".into()), Some("https://phone.example.com".into()), None, cx))?,
        "link" => bridge.update(cx, |b, cx| {
            b.show_for_capture(PairingShown::Link { url: "https://phone.example.com/#p=capture-fixed-pairing-link".into(), expires: CAPTURE_NOW + 180_000 }, cx)
        }),
        "emoji" => bridge.update(cx, |b, cx| b.show_for_capture(PairingShown::Compare([3, 17, 42, 58]), cx)),
        "phones" => {
            let day = 86_400_000;
            let phones = [
                PairMeta { pair_id: "capture-pixel".into(), device_name: "Pixel 9".into(), paired_at: CAPTURE_NOW - 12 * day, last_seen: CAPTURE_NOW - 30 * 60_000, build: "4f9a0c21b7e3d5aa".into(), ..PairMeta::default() },
                PairMeta { pair_id: "capture-galaxy".into(), device_name: "Galaxy S25".into(), paired_at: CAPTURE_NOW - 40 * day, last_seen: CAPTURE_NOW - day - 3_600_000, build: "4f9a0c21b7e3d5aa".into(), muted: true, ..PairMeta::default() },
            ];
            bridge.update(cx, |b, cx| b.add_capture_phones(&phones, cx))?;
        }
        "awake-off" => bridge.update(cx, |b, cx| b.set_keep_awake(false, cx)),
        "arm" => {
            let first = bridge.read(cx).file().pairs.first().map(|p| p.pair_id.clone()).ok_or("devices:arm needs a paired phone")?;
            if bridge.read(cx).form.remove_armed.as_ref() == Some(&first) {
                return Err("devices:arm changed nothing: its Remove is armed already".into());
            }
            bridge.update(cx, |b, cx| b.edit_form(|form| form.remove_armed = Some(first), cx));
            return Ok(());
        }
        other => return Err(format!("devices: `{other}` is not relay, link, emoji, phones, awake-off, arm, relay-at, pair, confirm or remove")),
    }
    let after = (bridge.read(cx).file().clone(), bridge.read(cx).pairing().cloned());
    if before == after {
        return Err(format!("devices:{rest} changed nothing"));
    }
    Ok(())
}

/// `sessions-dump:<file>`: the Mac's own session list, every row a person
/// can browse for (archived ones too), written to `<file>` as JSON, so a
/// live journey checks what the phone changed on the Mac. Scratch state
/// only: the probe's live journeys run on their own `BAAZ_STATE_DIR`.
#[cfg(feature = "probe")]
pub(crate) fn step_sessions_dump(list: &Entity<crate::session_list::SessionList>, file: &str, cx: &gpui::App) -> crate::steps::StepResult {
    if file.trim().is_empty() {
        return Err("sessions-dump:<file>".into());
    }
    // Never the person's own store: a journey names a scratch one.
    if !baaz_core::runtime::scratch_state() {
        return Err("sessions-dump runs only on a scratch BAAZ_STATE_DIR".into());
    }
    let rows: Vec<serde_json::Value> = list
        .read(cx)
        .sessions
        .iter()
        .filter_map(baaz_remote::rows::browse_row)
        .map(|row| serde_json::json!({ "id": row.id, "title": row.title, "project_id": row.project_id, "archived": row.archived, "provider": row.provider }))
        .collect();
    let text = serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?;
    std::fs::write(file.trim(), text).map_err(|e| e.to_string())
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
