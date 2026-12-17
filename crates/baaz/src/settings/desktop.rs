//! Settings › Desktop: what macOS must allow before agents can read and
//! drive the person's other apps. Three checks: Accessibility, Screen
//! Recording and the test capture that lets macOS 15+ show its one-time
//! capture alert while the person is here. The check itself never raises
//! a prompt or an alert; only Take a test capture does. The service runs
//! both off the UI thread ([`crate::terminal::service::TerminalService`]).
use super::*;
use crate::terminal::service::{Check, SetupView};

/// What one row of the page shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DesktopRow {
    pub id: &'static str,
    pub title: &'static str,
    pub status: String,
    pub description: &'static str,
    pub button: Option<DesktopButton>,
}

/// A row's button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DesktopButton {
    /// System Settings at this privacy pane.
    OpenPrivacy(&'static str),
    Relaunch,
    /// Copy the command that turns computer use on.
    CopyFix,
    TestCapture { busy: bool },
}

const ACCESSIBILITY_PANE: &str = "Privacy_Accessibility";
const SCREEN_RECORDING_PANE: &str = "Privacy_ScreenCapture";

fn check_words(check: Check) -> &'static str {
    match check {
        Check::Allowed => "Allowed",
        Check::NotAllowed => "Not allowed",
        Check::NeedsRelaunch => "Needs a relaunch",
    }
}

/// The page's rows for `view`: before the first answer every status is
/// "Checking…"; a check that failed says why on each row. When computer use
/// is off this run, one row says why and gives the command that fixes it,
/// in place of the checks.
pub(crate) fn desktop_rows(view: &SetupView) -> Vec<DesktopRow> {
    if let Some(off) = &view.off {
        return vec![DesktopRow {
            id: "desktop-off",
            title: "Computer use",
            status: match &off.fix {
                Some(fix) => format!("{} Run this in Terminal, then open Baaz from /Applications: {fix}", off.reason),
                None => off.reason.clone(),
            },
            description: "",
            button: off.fix.as_ref().map(|_| DesktopButton::CopyFix),
        }];
    }
    let status = |check: fn(&crate::terminal::service::Checked) -> Check| -> (String, Option<Check>) {
        match &view.checked {
            Some(Ok(checked)) => (check_words(check(checked)).to_owned(), Some(check(checked))),
            Some(Err(error)) => (format!("Couldn't check: {error}"), None),
            None => ("Checking…".to_owned(), None),
        }
    };
    let (accessibility, a) = status(|c| c.accessibility());
    let (recording, r) = status(|c| c.screen_recording());
    let (mut capture, c) = status(|c| c.capture());
    if c == Some(Check::NotAllowed) {
        capture = match &view.capture {
            Some(Err(error)) => format!("Didn't work: {error}"),
            _ => "Not taken yet".to_owned(),
        };
    } else if c == Some(Check::Allowed) {
        capture = "Done".to_owned();
    }
    vec![
        DesktopRow {
            id: "desktop-accessibility",
            title: "Accessibility",
            status: accessibility,
            description: "Lets agents read other apps' windows and press their controls.",
            button: (a == Some(Check::NotAllowed)).then_some(DesktopButton::OpenPrivacy(ACCESSIBILITY_PANE)),
        },
        DesktopRow {
            id: "desktop-screen-recording",
            title: "Screen Recording",
            status: recording,
            description: "Lets agents see other apps' windows.",
            button: match r {
                Some(Check::NotAllowed) => Some(DesktopButton::OpenPrivacy(SCREEN_RECORDING_PANE)),
                Some(Check::NeedsRelaunch) => Some(DesktopButton::Relaunch),
                _ => None,
            },
        },
        DesktopRow {
            id: "desktop-test-capture",
            title: "Test capture",
            status: capture,
            description: "From macOS 15, macOS asks once before Baaz captures a window. Take one now so the alert comes while you are here, not during an agent's work.",
            button: (c == Some(Check::NotAllowed)).then_some(DesktopButton::TestCapture { busy: view.capturing }),
        },
    ]
}

#[cfg(any(test, feature = "probe"))]
/// Whether the page shows Take a test capture, ready to press: what the
/// scripted step goes by.
pub(crate) fn test_capture_offered(view: &SetupView) -> bool {
    desktop_rows(view).iter().any(|row| row.button == Some(DesktopButton::TestCapture { busy: false }))
}

fn privacy_url(pane: &str) -> String {
    format!("x-apple.systempreferences:com.apple.preference.security?{pane}")
}

impl SettingsPage {
    pub(super) fn settings_desktop_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let rows = desktop_rows(&self.facts.desktop)
            .into_iter()
            .map(|row| {
                let control: AnyElement = match row.button {
                    Some(DesktopButton::OpenPrivacy(pane)) => {
                        let url = privacy_url(pane);
                        button(SharedString::from(format!("{}-open", row.id)), "Open System Settings")
                            .accessibility_label(format!("Open {} in System Settings", row.title))
                            .on_click(move |_, _, cx| cx.open_url(&url))
                            .into_any_element()
                    }
                    Some(DesktopButton::CopyFix) => {
                        let fix = self.facts.desktop.off.as_ref().and_then(|off| off.fix.clone()).unwrap_or_default();
                        button("desktop-copy-fix", "Copy command")
                            .accessibility_label("Copy the command that installs Baaz where agents can't change it")
                            .on_click(move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(fix.clone())))
                            .into_any_element()
                    }
                    Some(DesktopButton::Relaunch) => {
                        let relaunch = cx.listener(|_: &mut Self, _: &(), _, cx| cx.emit(SettingsEvent::RelaunchForDesktop));
                        button("desktop-relaunch", "Relaunch Baaz")
                            .accessibility_label("Relaunch Baaz so Screen Recording takes effect")
                            .on_click(move |_, window, cx| relaunch(&(), window, cx))
                            .into_any_element()
                    }
                    Some(DesktopButton::TestCapture { busy }) => {
                        let take = cx.listener(|_: &mut Self, _: &(), _, cx| cx.emit(SettingsEvent::DesktopTestCapture));
                        button("desktop-take-test-capture", if busy { "Capturing…" } else { "Take a test capture" })
                            .accessibility_label("Take a test capture of Baaz's window; macOS may ask once")
                            .disabled(busy)
                            .on_click(move |_, window, cx| take(&(), window, cx))
                            .into_any_element()
                    }
                    // A row with no description says its status below its
                    // title instead.
                    None if row.description.is_empty() => div().into_any_element(),
                    None => div()
                        .text_role(TextRole::Body, cx)
                        .text_color(p.fg_muted)
                        .child(row.status.clone())
                        .into_any_element(),
                };
                let description = if row.description.is_empty() {
                    row.status.clone()
                } else if row.button.is_some() {
                    format!("{}. {}", row.status, row.description)
                } else {
                    row.description.to_owned()
                };
                div()
                    .debug_selector(move || row.id.into())
                    .child(settings_row(row.title).description(description).control(control))
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        settings_sections_stack()
            .child(
                section("macOS permissions")
                    .rows(rows)
                    .note("Agents still ask on a card before they use each app. Baaz never answers macOS's own prompts for you."),
            )
            .into_any_element()
    }
}
