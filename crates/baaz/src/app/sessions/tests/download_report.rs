//! A download that ends in a session's Page is
//! reported — a row over that session's composer (where it landed, or why
//! nothing did) and, once, to its agent: the next page-tool result or the
//! next message's notice. Scripted provider and a fake page only.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::{recording_factory, Sent};
use super::*;
use aui_webview::{DownloadState, DownloadStatus, FakeWebBackend};

fn landed(id: u32, state: DownloadStatus) -> DownloadState {
    DownloadState { id, url: "http://127.0.0.1:5182/export".into(), file_name: "habits.csv".into(), path: "/tmp/baaz-dl-report/habits.csv".into(), received: 120, total: Some(120), state }
}

/// A fake page for `session` on a tab it owns, carrying `downloads`.
fn page_with_downloads(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, session: &str, downloads: Vec<DownloadState>) {
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.ensure_tabs_loaded(cx);
            let owner = crate::browser::Owner::Session(session.to_owned());
            let tab = harness.browser.update(cx, |browser, _| browser.tabs.open(None, owner, "http://127.0.0.1:5182/", None));
            let mut backend = FakeWebBackend::new();
            for download in downloads {
                backend.script_download(download);
            }
            let state = cx.new(|cx| aui_webview::WebviewState::new(Box::new(backend), cx));
            harness.browser.update(cx, |browser, _| {
                browser.pages.states.insert(tab, state);
            });
        })
    });
    // The page's poll folds the scripted events in.
    vc.executor().advance_clock(std::time::Duration::from_millis(200));
    vc.run_until_parked();
}

fn sent_text(sent: &Sent, starting: &str) -> String {
    sent.lock().unwrap().iter().rev().find(|s| s.0.starts_with(starting)).map(|s| s.0.clone()).unwrap_or_default()
}

#[gpui::test]
fn a_download_in_a_session_page_is_reported_to_the_session_and_its_agent(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("download-report");
    let root = folder(&state.2, false);
    let (factory, sent) = recording_factory();
    let (baaz, vc, id) = session_with(cx, &root, factory);
    let runtime = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap().read(cx).runtime().clone());
    let _ = crate::download_notes::take(&id);

    page_with_downloads(&baaz, vc, &id, vec![landed(3, DownloadStatus::Complete)]);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.report_session_downloads(cx)));
    let (banner, action) = vc.update(|_, cx| (runtime.read(cx).notices.banner_text().map(str::to_owned), runtime.read(cx).banner_action_for_test()));
    assert_eq!(banner.as_deref(), Some("Downloaded habits.csv to /tmp/baaz-dl-report."), "the session's row says where it landed");
    assert_eq!(action, Some(crate::session::BannerAction::RevealDownload("/tmp/baaz-dl-report/habits.csv".into())), "Show in Finder reveals it");

    // Reported once: a second pass finds nothing new.
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.dismiss_banner(cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.report_session_downloads(cx)));
    assert_eq!(vc.update(|_, cx| runtime.read(cx).notices.banner_text().map(str::to_owned)), None, "an ended download is told once");

    // No tool call came first: the next message carries it, once.
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.send_or_queue("did it download?".to_owned(), cx)));
    vc.run_until_parked();
    let first = sent_text(&sent, "did it download?");
    assert!(first.contains("/tmp/baaz-dl-report/habits.csv") && first.contains("landed at"), "the agent hears where it landed: {first}");
    assert!(crate::download_notes::take(&id).is_empty(), "and nothing waits after");

    // A failed one says so, with no Show in Finder.
    page_with_downloads(&baaz, vc, &id, vec![landed(4, DownloadStatus::Cancelled)]);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.report_session_downloads(cx)));
    let (banner, action) = vc.update(|_, cx| (runtime.read(cx).notices.banner_text().map(str::to_owned), runtime.read(cx).banner_action_for_test()));
    assert!(banner.as_deref().is_some_and(|b| b.contains("failed") && b.contains("No file was saved")), "{banner:?}");
    assert_eq!(action, None);
    let notes = crate::download_notes::take(&id);
    assert!(notes.len() == 1 && notes[0].contains("did not land"), "{notes:?}");

    // A download still arriving is not reported.
    page_with_downloads(&baaz, vc, &id, vec![landed(5, DownloadStatus::Downloading)]);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.report_session_downloads(cx)));
    assert!(crate::download_notes::take(&id).is_empty(), "nothing ended, nothing told");
    cleanup(&root, state);
}
