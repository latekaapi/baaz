//! A desktop screenshot's card once the driver has pruned its kept file.

use aui_protocol::{ToolBody, ToolCall, ToolStatus};

/// What a desktop screenshot's card says once its kept file is gone: the
/// driver keeps a session's pictures a day (`desktop_core::server::KEEP_IMAGES_FOR`).
pub(crate) const SHOT_REMOVED: &str = "Image removed after a day";

/// A finished desktop screenshot whose file under `desktop-runs/` is gone
/// was pruned: its card says so instead of drawing an empty stand-in with
/// nothing to open. Browser shots, kept elsewhere, are left as they are.
pub(crate) fn note_a_pruned_shot(body: &mut ToolBody, status: ToolStatus) {
    if matches!(status, ToolStatus::Pending | ToolStatus::Running) {
        return;
    }
    if let ToolBody::Browser { screenshot: Some(path), caption, .. } = body {
        let pruned = std::path::Path::new(path.as_str()).components().any(|part| part.as_os_str() == "desktop-runs") && !std::path::Path::new(path.as_str()).is_file();
        if pruned && caption.is_none() {
            *caption = Some(SHOT_REMOVED.to_owned());
        }
    }
}

/// A call's body as its card shows it: a pruned desktop shot is noted.
pub(crate) fn body_of(call: &ToolCall) -> ToolBody {
    let mut body = call.body.clone();
    note_a_pruned_shot(&mut body, call.status);
    body
}
