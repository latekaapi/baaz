//! The macOS open panel, for every "choose a file or folder" in Baaz.

use gpui::{App, PathPromptOptions, Task};
use std::path::PathBuf;

/// Ask for paths; `None` is a cancel (or a panel that failed, logged).
///
/// The panel opens behind everything when Baaz is not the active app, so it
/// is brought forward first. When the panel goes, AppKit may make none of
/// Baaz's windows key (Chromium's own windows stand among them): the
/// composer then looked focused and typing went nowhere (F-204), so
/// the main window is made key again.
pub(crate) fn pick_paths(files: bool, directories: bool, multiple: bool, prompt: Option<&'static str>, cx: &mut App) -> Task<Option<Vec<PathBuf>>> {
    cx.activate(true);
    let paths = cx.prompt_for_paths(PathPromptOptions { files, directories, multiple, prompt: prompt.map(Into::into) });
    cx.spawn(async move |cx| {
        let answer = paths.await;
        cx.update(|cx| {
            if let Some(main) = cx.windows().into_iter().find_map(|window| window.downcast::<gpui_kit::component::Root>()) {
                let _ = main.update(cx, |_, window, _| window.activate_window());
            }
        });
        match answer {
            Ok(Ok(picked)) => picked,
            Ok(Err(error)) => {
                crate::baaz_log!("file panel: {error:#}");
                None
            }
            Err(_) => {
                crate::baaz_log!("file panel: gone before it answered");
                None
            }
        }
    })
}
