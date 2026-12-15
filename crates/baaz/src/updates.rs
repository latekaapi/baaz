//! Daily, read-only release notices. Both surfaces open the same trusted page.
use crate::app::Harness;
use crate::layout::{Layout, LayoutGlobal as _};
use aui::feedback::{banner, Banner, BannerActionStyle, BannerKind, BannerRun};
use gpui::{prelude::*, AnyElement, App, Context, Window};
use std::time::Duration;

const FEED: &str = "https://api.github.com/repos/latekaapi/baaz/releases/latest";
const RELEASES: &str = "https://github.com/latekaapi/baaz/releases/latest";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const DAY: u64 = 24 * 60 * 60;

#[derive(serde::Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

// Only canonical stable tags, even for a manually edited cache.
fn stable(s: &str) -> Option<(u64, u64, u64)> {
    let (a, b, c) = baaz_core::provider_status::version_triplet(s)?;
    (s == format!("{a}.{b}.{c}")).then_some((a, b, c))
}

fn newer(current: &str, response: Option<&[u8]>) -> Option<String> {
    let release: Release = serde_json::from_slice(response?).ok()?;
    let tag = release.tag_name.strip_prefix('v').unwrap_or(&release.tag_name);
    (!release.draft && !release.prerelease && stable(tag)? > stable(current)?).then(|| tag.to_owned())
}

fn request() -> std::process::Command {
    // The process helper inherits the environment. Clear it before curl,
    // skip curlrc, and never follow redirects or send credentials.
    let mut command = std::process::Command::new("/usr/bin/env");
    command.args(["-i", "/usr/bin/curl", "-q", "--silent", "--fail", "--proto", "=https",
        "--max-time", "12", "--max-filesize", "65530", "--user-agent", "Baaz",
        "--write-out", "\n%{http_code}", FEED]);
    command
}

fn fetch() -> Option<String> {
    let result = provider::runtime::probe::run(&request(), Duration::from_secs(15));
    result.ok().and_then(|out| from_response(&out))
}

fn from_response(out: &provider::runtime::probe::ProbeOutput) -> Option<String> {
    if out.timed_out || out.code != Some(0) {
        return None;
    }
    newer(CURRENT, Some(out.stdout.strip_suffix("\n200")?.as_bytes()))
}

fn due(layout: &Layout, now: u64) -> bool {
    layout.check_updates && (layout.last_update_check == 0 || now.saturating_sub(layout.last_update_check) >= DAY)
}

// One task per process. Reserve the day before leaving the UI thread, so
// closing the app mid-request or an offline start doesn't trigger retries.
pub(crate) fn start(cx: &mut App) {
    if cfg!(test) || crate::runtime::lanes_scripted() {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(5)).await;
        loop {
            let now = crate::clock::unix_secs();
            if cx.update(|cx| due(Layout::get(cx), now)) {
                cx.update(|cx| Layout::update(cx, |layout| layout.last_update_check = now));
                let version = cx.background_executor().spawn(async { fetch() }).await;
                cx.update(|cx| {
                    if Layout::get(cx).check_updates {
                        Layout::update(cx, |layout| layout.available_update = version);
                    }
                });
            }
            cx.background_executor().timer(Duration::from_secs(900)).await;
        }
    }).detach();
}

pub(crate) fn available(layout: &Layout) -> Option<&str> {
    let tag = layout.available_update.as_deref()?;
    (layout.check_updates && stable(tag)? > stable(CURRENT)?).then_some(tag)
}

pub(crate) fn notice(id: &'static str, version: &str) -> Banner {
    let text = format!("Baaz {version} is available.");
    banner(id, BannerKind::Info, vec![BannerRun::Text(text.into())])
        .action("View release", BannerActionStyle::Ghost)
}

impl Harness {
    pub(crate) fn view_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ingest_external_urls(vec![RELEASES.to_owned()], window, cx);
    }

    pub(crate) fn update_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = notice("release-notice", available(Layout::get(cx))?);
        let shell = cx.entity().downgrade();
        Some(row.on_action(move |window, cx| {
            let _ = shell.update(cx, |this, cx| this.view_release(window, cx));
        }).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_newer_stable_release_produces_a_notice() {
        let current = "1.9.0";
        for tag in ["v1.9.0", "1.8.12", "0.12.30", "1.10.0-beta", "v01.10.0", "v1.10", "v1.10.0.1", "1.10.0\n"] {
            let json = serde_json::json!({"tag_name":tag}).to_string();
            assert_eq!(newer(current, Some(json.as_bytes())), None, "{tag:?}");
        }
        assert_eq!(newer(current, None), None, "offline");
        assert_eq!(newer(current, Some(b"bad response")), None);
        assert_eq!(newer(current, Some(br#"{"tag_name":"v2.0.0","draft":true}"#)), None);
        assert_eq!(newer(current, Some(br#"{"tag_name":"v2.0.0","prerelease":true}"#)), None);
        let feed = br#"{"tag_name":"v1.10.0","html_url":"https://invalid.example/"}"#;
        assert_eq!(newer(current, Some(feed)).as_deref(), Some("1.10.0"));
        assert_eq!(newer(current, Some(br#"{"tag_name":"2.0.0"}"#)).as_deref(), Some("2.0.0"));
    }

    #[test]
    fn general_has_a_persistent_update_opt_out() {
        let mut layout: crate::layout::Layout = serde_json::from_str("{}").unwrap();
        assert!(crate::settings::apply_setting(&mut layout, "check_updates", false));
        assert_eq!(crate::settings::setting_home("check_updates"), Some("general"));
        assert_eq!(serde_json::to_value(layout).unwrap()["checkUpdates"], false);
    }

    #[test]
    fn a_restart_and_an_offline_check_share_the_daily_limit() {
        let mut layout: Layout = serde_json::from_str("{}").unwrap();
        assert!(due(&layout, DAY));
        layout.last_update_check = DAY;
        let mut saved: Layout = serde_json::from_value(serde_json::to_value(layout).unwrap()).unwrap();
        assert!(!due(&saved, DAY - 1));
        assert!(!due(&saved, 2 * DAY - 1));
        assert!(due(&saved, 2 * DAY));
        saved.available_update = Some(CURRENT.to_owned());
        assert_eq!(available(&saved), None, "already installed");
        saved.available_update = Some("999.1.0".into());
        assert_eq!(available(&saved), Some("999.1.0"));
        assert!(crate::settings::apply_setting(&mut saved, "check_updates", false));
        assert!(!due(&saved, 2 * DAY));
        assert_eq!(available(&saved), None);
        assert!(saved.available_update.is_none());
    }

    #[test]
    fn only_a_completed_successful_response_is_usable() {
        let mut out = provider::runtime::probe::ProbeOutput {
            code: Some(0), timed_out: false, stderr: String::new(),
            stdout: "{\"tag_name\":\"v999.1.0\"}\n200".into(),
        };
        assert_eq!(from_response(&out).as_deref(), Some("999.1.0"));
        out.timed_out = true;
        assert_eq!(from_response(&out), None);
        out.timed_out = false;
        out.code = Some(22);
        assert_eq!(from_response(&out), None);
        out.code = Some(0);
        out.stdout = out.stdout.replace("200", "302");
        assert_eq!(from_response(&out), None);
    }

    #[cfg(feature = "probe")]
    #[gpui::test]
    fn view_release_opens_the_fixed_page_in_a_person_tab(cx: &mut gpui::TestAppContext) {
        use crate::test_support::*;
        let state = hermetic_state("release-page");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = boot_signed_in(vc, &state.2);
        vc.update(|window, cx| {
            assert!(crate::runtime::fake_browser());
            Layout::stage(cx, |layout| layout.available_update = Some("999.1.0".to_owned()));
            baaz.update(cx, |shell, cx| {
                assert!(shell.update_banner(cx).is_some());
                shell.view_release(window, cx);
            });
            let browser = baaz.read(cx).browser.read(cx);
            let tabs = browser.tabs.ordered_tabs(&crate::browser::Owner::Person, browser.browse_space().as_deref());
            assert_eq!(tabs.last().map(|tab| tab.url.as_str()), Some(RELEASES));
        });
        crate::store::flush_all();
        let saved: Layout = serde_json::from_slice(&std::fs::read(state.2.join("layout.json")).unwrap()).unwrap();
        assert_eq!(available(&saved), Some("999.1.0"));
        restore_state(state);
    }

    #[test]
    fn the_anonymous_request_has_no_user_configuration_or_identifiers() {
        let command = request();
        assert_eq!(command.get_program(), "/usr/bin/env");
        assert!(command.get_args().eq(["-i", "/usr/bin/curl", "-q", "--silent", "--fail", "--proto", "=https",
            "--max-time", "12", "--max-filesize", "65530", "--user-agent", "Baaz",
            "--write-out", "\n%{http_code}", "https://api.github.com/repos/latekaapi/baaz/releases/latest"]));
        assert_eq!(RELEASES, "https://github.com/latekaapi/baaz/releases/latest");
    }
}
