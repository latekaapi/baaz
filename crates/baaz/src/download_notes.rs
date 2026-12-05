//! A download that ends in a session's Page is reported (docs/90 8.9,
//! F-057). The hand repro on 92030a47 (docs/90-evidence/s7/live-log.md)
//! showed the file lands — a `Content-Disposition` response and a script's
//! blob `<a download>` alike, in a Browse tab and in a session's Page — but
//! nobody is told: the agent read the web app's own "Download started." and
//! the session showed nothing. So the landed path, or the failure with its
//! reason, goes two ways:
//!
//! - to the person: a row over the session's composer
//!   ([`crate::session::SessionRuntime::show_download`]) with Show in Finder;
//! - to the agent: the next `browser_*` tool result in that session carries
//!   it (`downloads`), or, when no tool call comes first, a notice after the
//!   person's next message — whichever is first, once.
//!
//! The agent's half waits here, by session id, until one of the two takes it,
//! and so does what a branch or a moved session is told of its folder
//! ([`crate::branches::branch_folder_note`]).
//! Rule 10: holder `NOTES`; takers `take` (the tool reply in
//! `terminal::service`, the provider submit in `session::commands`),
//! `forget` (the session left the list, `Harness::forget_sessions`) and
//! `rekey` (a provisional id became the real one, `Harness::rekey_session`).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use aui_webview::{DownloadState, DownloadStatus};

fn notes() -> &'static Mutex<HashMap<String, Vec<String>>> {
    static NOTES: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    NOTES.get_or_init(Default::default)
}

/// Queue `note` for the agent of `session`.
pub(crate) fn push(session: &str, note: String) {
    notes().lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(session.to_owned()).or_default().push(note);
}

/// Every note waiting for `session`'s agent, oldest first; none wait after.
pub(crate) fn take(session: &str) -> Vec<String> {
    notes().lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(session).unwrap_or_default()
}

/// `session` left the list: its waiting notes go unsaid.
pub(crate) fn forget(session: &str) {
    notes().lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(session);
}

/// `old` became `new`: its waiting notes wait for `new`, after any of its own.
pub(crate) fn rekey(old: &str, new: &str) {
    let mut notes = notes().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(moved) = notes.remove(old) {
        notes.entry(new.to_owned()).or_default().extend(moved);
    }
}

/// Why an ended download has no file, in a few words.
fn failure_words(status: DownloadStatus) -> &'static str {
    match status {
        DownloadStatus::Cancelled => "it was cancelled",
        _ => "it was interrupted",
    }
}

/// The file's name: the engine's, else the path's last part.
fn name_of(download: &DownloadState) -> String {
    if !download.file_name.trim().is_empty() {
        return download.file_name.clone();
    }
    std::path::Path::new(&download.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "the file".to_owned())
}

/// What the agent is told about an ended download.
pub(crate) fn agent_note(download: &DownloadState) -> String {
    match download.state {
        DownloadStatus::Complete => format!(
            "A download from your page finished: {} landed at {} ({} bytes). It is on disk; open or read it from there.",
            name_of(download),
            download.path,
            download.received
        ),
        status => format!(
            "A download from your page failed: {} from {} did not land ({}). No file was saved.",
            name_of(download),
            download.url,
            failure_words(status)
        ),
    }
}

/// The session row's words: where the file landed (the folder, with `~`
/// for home), or why it did not.
pub(crate) fn row_text(download: &DownloadState) -> String {
    match download.state {
        DownloadStatus::Complete => {
            let folder = std::path::Path::new(&download.path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let home = std::env::var("HOME").unwrap_or_default();
            let folder = match folder.strip_prefix(&home) {
                Some(rest) if !home.is_empty() => format!("~{rest}"),
                _ => folder,
            };
            format!("Downloaded {} to {folder}.", name_of(download))
        }
        status => format!("The download of {} failed: {}. No file was saved.", name_of(download), failure_words(status)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn download(state: DownloadStatus) -> DownloadState {
        DownloadState { id: 3, url: "http://127.0.0.1:5182/export".into(), file_name: "habits.csv".into(), path: "/Users/x/Downloads/habits.csv".into(), received: 120, total: Some(120), state }
    }

    #[test]
    fn a_note_waits_for_its_session_and_is_taken_once() {
        push("s-dl-a", agent_note(&download(DownloadStatus::Complete)));
        push("s-dl-b", "other".into());
        let taken = take("s-dl-a");
        assert_eq!(taken.len(), 1);
        assert!(taken[0].contains("/Users/x/Downloads/habits.csv"), "{taken:?}");
        assert!(take("s-dl-a").is_empty(), "taken once");
        assert_eq!(take("s-dl-b"), ["other"], "another session's note stays its own");
    }

    #[test]
    fn a_failed_download_says_no_file_landed() {
        let note = agent_note(&download(DownloadStatus::Cancelled));
        assert!(note.contains("did not land") && note.contains("cancelled"), "{note}");
        assert!(row_text(&download(DownloadStatus::Failed)).contains("No file was saved"));
        assert!(row_text(&download(DownloadStatus::Complete)).starts_with("Downloaded habits.csv to "));
    }
}
