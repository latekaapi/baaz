//! A file watcher on the right pane's project root, so Changes and Files
//! refresh when the disk changes instead of on a 2 s poll paced by render
//! (perf audit 2026-10-16: an idle window went stale, a busy one forked six
//! git commands every 2 s).
//!
//! A `file://` page in a session's Page gets its own watch ([`PageWatch`],
//! docs/90 10.3) on its folder, rung only by the page and what it loads.
//!
//! FSEvents can be late or silent for minutes (F-159), so neither watch is
//! trusted alone: [`Stamps`] of the few files on screen are compared on the
//! pane's slow tick and when a turn ends (docs/90 10.10).
//!
//! FSEvents through `notify`, recursive. Paths that change constantly and
//! never change what the pane shows — build output, dependency folders,
//! git's object store — are dropped before they wake anything.

use std::path::{Path, PathBuf};

use crate::git_ops::ContentStamp;
use futures::channel::mpsc::{unbounded, UnboundedReceiver};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

/// A live watch on one root. Dropping it stops the watch.
pub struct RightWatch {
    root: PathBuf,
    _watcher: RecommendedWatcher,
}

impl RightWatch {
    /// Watch `root`; every change that matters sends one `()` on the
    /// returned channel. `None` when the platform refuses the watch.
    pub fn start(root: &Path) -> Option<(Self, UnboundedReceiver<()>)> {
        let (tx, rx) = unbounded();
        let watched = root.to_path_buf();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            if event.paths.iter().any(|path| matters(&watched, path)) {
                let _ = tx.unbounded_send(());
            }
        })
        .ok()?;
        watcher.watch(root, RecursiveMode::Recursive).ok()?;
        Some((Self { root: root.to_path_buf(), _watcher: watcher }, rx))
    }

    /// The root this watch follows.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// A live watch on a `file://` page's folder (docs/90 10.3): the page's
/// file and the local files a page loads (its stylesheets, scripts,
/// pictures, fonts) ring it; anything else written beside it does not.
/// Dropping it stops the watch.
pub struct PageWatch {
    file: PathBuf,
    _watcher: RecommendedWatcher,
}

impl PageWatch {
    /// Watch the folder holding `file`; every change that can change the
    /// page sends one `()`. `None` when the file has no folder or the
    /// platform refuses the watch.
    pub fn start(file: &Path) -> Option<(Self, UnboundedReceiver<()>)> {
        let folder = file.parent()?.to_path_buf();
        let (tx, rx) = unbounded();
        let page = file.to_path_buf();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            // An atomic save renames a temporary over the file: the event
            // names either path, and the page's own name is among them.
            if event.paths.iter().any(|path| page_change_matters(&page, path)) {
                let _ = tx.unbounded_send(());
            }
        })
        .ok()?;
        watcher.watch(&folder, RecursiveMode::Recursive).ok()?;
        Some((Self { file: file.to_path_buf(), _watcher: watcher }, rx))
    }

    /// The page file this watch follows.
    pub fn file(&self) -> &Path {
        &self.file
    }
}

/// What a page loads from disk besides itself.
const PAGE_ASSETS: &[&str] = &[
    "html", "htm", "xhtml", "css", "js", "mjs", "json", "svg", "png", "jpg", "jpeg", "gif", "webp", "avif", "ico", "woff",
    "woff2", "ttf", "otf",
];

/// Whether a change at `path` can change the page at `file`: the file
/// itself, or a page asset under its folder outside [`NOISY`] folders.
pub fn page_change_matters(file: &Path, path: &Path) -> bool {
    if path == file {
        return true;
    }
    let Some(folder) = file.parent() else { return false };
    let Ok(rel) = path.strip_prefix(folder) else { return false };
    if rel.components().any(|c| NOISY.contains(&c.as_os_str().to_string_lossy().as_ref()) || c.as_os_str().to_string_lossy().starts_with('.')) {
        return false;
    }
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).is_some_and(|e| PAGE_ASSETS.contains(&e.as_str()))
}

/// A few files as they stood on disk at one look; `None` for one that is not
/// there. Two looks that differ mean one of them was written, whatever the
/// file events said.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stamps(std::collections::BTreeMap<PathBuf, Option<ContentStamp>>);

/// The most files a page's stamps cover, and the largest file read for the
/// names in it.
const PAGE_FILES_CAP: usize = 200;
const PAGE_TEXT_CAP: u64 = 2 * 1024 * 1024;

impl Stamps {
    /// `files` as they are now.
    pub fn of(files: impl IntoIterator<Item = PathBuf>) -> Self {
        Self(files.into_iter().map(|file| (file.clone(), ContentStamp::read(&file))).collect())
    }

    /// The `file://` page `file` and the local assets it names, as they are
    /// now: every file name in it — and in the stylesheets, scripts and pages
    /// those names lead to — that could change the page
    /// ([`page_change_matters`]). Nothing is walked: a page with few files
    /// costs a few `stat`s. Blocking.
    pub fn of_page(file: &Path) -> Self {
        let mut seen = std::collections::BTreeMap::from([(file.to_path_buf(), ContentStamp::read(file))]);
        let mut texts = vec![file.to_path_buf()];
        while let Some(at) = texts.pop() {
            let small = std::fs::metadata(&at).is_ok_and(|meta| meta.is_file() && meta.len() <= PAGE_TEXT_CAP);
            let Some(text) = small.then(|| std::fs::read_to_string(&at).ok()).flatten() else { continue };
            let Some(folder) = at.parent() else { continue };
            for name in text.split(|c: char| c.is_whitespace() || "\"'`()<>=,;".contains(c)) {
                let name = name.split(['#', '?']).next().unwrap_or(name);
                if name.is_empty() || name.contains("://") || name.starts_with("//") || !name.contains('.') {
                    continue;
                }
                let path = normal(&folder.join(name));
                if seen.len() >= PAGE_FILES_CAP || seen.contains_key(&path) || !page_change_matters(file, &path) {
                    continue;
                }
                let reads_on = path.extension().is_some_and(|e| ["css", "js", "mjs", "html", "htm"].iter().any(|text| e.eq_ignore_ascii_case(text)));
                seen.insert(path.clone(), ContentStamp::read(&path));
                if reads_on {
                    texts.push(path);
                }
            }
        }
        Self(seen)
    }
}

/// `path` without its `.` and `..` parts.
fn normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// Folders whose churn never changes what Changes or Files show.
const NOISY: &[&str] = &["target", "node_modules", ".next", "dist", "build", ".venv", "__pycache__"];

/// Whether a change at `path` under `root` can change the pane: anything in
/// the worktree outside [`NOISY`] folders, and in `.git` only what moves the
/// status (the index, HEAD, refs).
pub fn matters(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else { return true };
    let mut parts = rel.components().map(|c| c.as_os_str().to_string_lossy());
    match parts.next().as_deref() {
        None => true,
        Some(".git") => matches!(parts.next().as_deref(), Some("index" | "HEAD" | "refs" | "packed-refs")),
        Some(first) if NOISY.contains(&first) => false,
        Some(_) => !rel.components().any(|c| NOISY.contains(&c.as_os_str().to_string_lossy().as_ref())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changes_the_pane_can_show_matter() {
        let root = Path::new("/work/repo");
        assert!(matters(root, Path::new("/work/repo/src/lib.rs")));
        assert!(matters(root, Path::new("/work/repo/.git/index")));
        assert!(matters(root, Path::new("/work/repo/.git/refs/heads/main")));
        assert!(!matters(root, Path::new("/work/repo/.git/objects/ab/cdef")));
        assert!(!matters(root, Path::new("/work/repo/target/debug/baaz")));
        assert!(!matters(root, Path::new("/work/repo/web/node_modules/x/index.js")));
        assert!(matters(root, Path::new("/elsewhere/file")), "an unknown path errs toward a refresh");
    }

    /// docs/90 10.3: the page and what it loads ring a page's watch; notes
    /// and build output beside it do not.
    #[test]
    fn only_the_page_and_its_assets_ring_a_page_watch() {
        let page = Path::new("/work/site/index.html");
        assert!(page_change_matters(page, page));
        assert!(page_change_matters(page, Path::new("/work/site/css/style.css")));
        assert!(page_change_matters(page, Path::new("/work/site/app.js")));
        assert!(page_change_matters(page, Path::new("/work/site/img/logo.PNG")));
        assert!(!page_change_matters(page, Path::new("/work/site/notes.md")));
        assert!(!page_change_matters(page, Path::new("/work/site/node_modules/x/index.js")));
        assert!(!page_change_matters(page, Path::new("/work/site/.git/index")));
        assert!(!page_change_matters(page, Path::new("/work/other/style.css")), "outside the page's folder");
    }

    /// docs/90 10.10 (F-159): with no file event at all, a write to the page
    /// or to anything it names — a stylesheet, a font that stylesheet names,
    /// an asset not there yet — is a different look; a note beside it, and a
    /// second look at the same files, are not.
    #[test]
    fn a_pages_stamps_tell_a_write_without_any_event() {
        let dir = std::env::temp_dir().join(format!("baaz-page-stamps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("css")).expect("dir");
        let page = dir.join("index.html");
        std::fs::write(&page, "<link href=\"./css/a.css?v=1\"><img src='later.png'><script src=https://x.test/y.js></script>").expect("page");
        std::fs::write(dir.join("css/a.css"), "@font-face{src:url(../f.woff2)}").expect("css");
        std::fs::write(dir.join("f.woff2"), "1").expect("font");
        let look = || Stamps::of_page(&page);
        let mut last = look();
        assert_eq!(last, look(), "nothing was written");
        std::fs::write(dir.join("notes.md"), "beside it").expect("note");
        assert_eq!(last, look(), "a file the page does not name");
        for (file, text) in [("index.html", "<link href=css/a.css><img src=later.png>"), ("css/a.css", "@font-face{src:url(../f.woff2)} "), ("f.woff2", "2"), ("later.png", "x")] {
            std::fs::write(dir.join(file), text).expect("write");
            let now = look();
            assert_ne!(last, now, "{file} was written");
            last = now;
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_under_the_root_rings_the_watch() {
        use notify::Watcher as _;
        use std::time::{Duration, Instant};
        let dir = std::env::temp_dir().join(format!("baaz-right-watch-{}", std::process::id()));
        let control = dir.with_extension("control");
        for folder in [&dir, &control] {
            let _ = std::fs::remove_dir_all(folder);
            std::fs::create_dir_all(folder).expect("dir");
        }
        let dir = dir.canonicalize().expect("canonical");
        let control = control.canonicalize().expect("canonical");
        let (_watch, mut rx) = RightWatch::start(&dir).expect("watch starts");
        // A bare `notify` watch on a folder beside it, written in the same
        // moment and read over the same window: whether FSEvents delivers
        // here at all right now (docs/90 5.10: this machine's fseventsd
        // delivers late or not at all, 3 s to more than 90 s with a bare
        // FSEventStream, Dec 2026). Judged one after the other, a late
        // flush landed in the bare watch's later window while the watch's
        // own window had already closed, and the test failed on the OS.
        let (control_tx, control_rx) = std::sync::mpsc::channel();
        let mut bare = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if event.is_ok() {
                let _ = control_tx.send(());
            }
        })
        .expect("bare watch");
        bare.watch(&control, RecursiveMode::Recursive).expect("bare watch starts");
        // FSEvents needs a moment to arm before the first write is seen.
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(dir.join("seen.txt"), b"x").expect("write");
        std::fs::write(control.join("control.txt"), b"x").expect("write");
        let mut deadline = Instant::now() + Duration::from_secs(5);
        let (mut rang, mut delivered) = (false, false);
        while !rang && Instant::now() < deadline {
            rang = rx.try_recv().is_ok();
            if !delivered && control_rx.try_recv().is_ok() {
                delivered = true;
                // The OS is delivering: the watch gets the same flush's
                // grace from this moment, however late it came.
                deadline = deadline.max(Instant::now() + Duration::from_secs(2));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        delivered |= control_rx.try_recv().is_ok();
        drop(bare);
        let _ = std::fs::remove_dir_all(&control);
        let _ = std::fs::remove_dir_all(&dir);
        if !rang && !delivered {
            // A missed ring here says nothing of the watch, and the pane's
            // fallback poll covers it.
            eprintln!("right_watch: FSEvents delivered nothing to a bare watch in the same 5 s either; not judged here");
            return;
        }
        assert!(rang, "a write in the watched root wakes the pane");
    }
}
