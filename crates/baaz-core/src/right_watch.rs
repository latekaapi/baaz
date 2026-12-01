//! A file watcher on the right pane's project root, so Changes and Files
//! refresh when the disk changes instead of on a 2 s poll paced by render
//! (perf audit 2026-10-16: an idle window went stale, a busy one forked six
//! git commands every 2 s).
//!
//! FSEvents through `notify`, recursive. Paths that change constantly and
//! never change what the pane shows — build output, dependency folders,
//! git's object store — are dropped before they wake anything.

use std::path::{Path, PathBuf};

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
