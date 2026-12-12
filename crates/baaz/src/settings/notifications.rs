//! Settings › Notifications.
use super::*;

impl SettingsPage {
    /// Notifications (task 3.3, 3.5, docs/90 9.6): when macOS has Baaz's
    /// notifications off — refused, or the alert never answered — a row
    /// says so with Open System Settings; then which moves post a Mac notification,
    /// the sound, and the Dock badge. macOS asks permission the first time
    /// one fires; the note says so, since the switches cannot.
    pub(super) fn settings_notifications_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let prefs = crate::layout::Layout::get(cx).notify_prefs();
        // docs/90 9.6: when macOS will not show them, the page says
        // so above the switches, with the way to turn them on.
        let off = crate::attention::Notifier::authorization().off().then(|| {
            settings_row(NOTIFICATIONS_OFF)
                .description("Baaz's switches below take effect once macOS allows them.")
                .control(
                    div().debug_selector(|| "settings-notifications-open-system".into()).child(
                        button("settings-notifications-open-system", "Open System Settings")
                            .accessibility_label("Open the Notifications settings for Baaz in System Settings")
                            .on_click(|_, _, cx| cx.open_url(&notification_settings_url())),
                    ),
                )
                .into_any_element()
        });
        let events = vec![
            self.settings_switch_row("notify_needs_you", "Needs you", "A session waits for your approval or answer.", prefs.needs_you, cx),
            self.settings_switch_row("notify_done", "Finished", "A turn finished while you were in another session or app.", prefs.done, cx),
            self.settings_switch_row("notify_failed", "Failed", "A turn stopped with an error.", prefs.failed, cx),
        ];
        // MacOS has a switch of its own for the badge.
        let badge = if prefs.badge && crate::attention::Notifier::badge_hidden() {
            "macOS hides it. Turn on “Badge application icon” for Baaz in System Settings › Notifications."
        } else {
            "Count the sessions that need you on the Dock icon."
        };
        let extras = vec![
            self.settings_switch_row("notify_sound", "Sound", "Play a short sound with each notification.", prefs.sound, cx),
            self.settings_switch_row("notify_badge", "Dock badge", badge, prefs.badge, cx),
        ];
        let mut stack = settings_sections_stack();
        if let Some(off) = off {
            stack = stack.child(section("macOS").rows(vec![off]));
        }
        stack
            .child(
                section("Notify me when")
                    .rows(events)
                    .note("Nothing is sent for the session you are looking at. macOS asks once, when Baaz starts, whether to allow notifications."),
            )
            .child(section("Also").rows(extras))
            .into_any_element()
    }
}
