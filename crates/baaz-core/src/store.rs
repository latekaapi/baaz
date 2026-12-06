//! Baaz's own on-disk state, next to Muse's rather than inside it.
//!
//! Muse owns `~/.config/muse` and `~/.local/share/muse`; Baaz never
//! writes to either. What Baaz has to remember lives under
//! `~/Library/Application Support/baaz`, which is the macOS answer for an
//! application's own state.
//!
//! The session facts, records, turns, attachments, prompt history and
//! journals are rows of `baaz.db` ([`crate::db`]), beside the search index
//! rather than inside it. This module keeps the rest — preferences, caches,
//! projects — as JSON files, and resolves the directory for both.
//!
//! Two rules for the JSON files:
//!
//! * **Every write is atomic.** A file is written beside itself and renamed,
//!   so a crash mid-write leaves the previous state rather than half of the
//!   next one.
//! * **A damaged file is never wiped.** A missing file yields the default
//!   quietly. A file this build cannot parse (truncated, hand-edited, written
//!   by a newer build) is renamed aside to `<name>.corrupt-<ts>`, logged and
//!   reported ([`take_problems`] → one toast); the last good copy
//!   (`<name>.bak`, kept by [`write_authored`]) is read instead when there is
//!   one. A failed write is reported the same way and returns its error.

use std::path::PathBuf;

/// The state directory a run named with `BAAZ_STATE_DIR` — the one place
/// that reads the variable, shared with the provider crate's resolver
/// ([`provider::child_env::state_dir_override`]) so every caller agrees. An
/// empty value is unset: `BAAZ_STATE_DIR=""` used to write relative to the
/// working directory (docs/81 B D-9).
pub fn state_dir_override() -> Option<PathBuf> {
    provider::child_env::state_dir_override()
}

/// `~/Library/Application Support/baaz`, honouring `BAAZ_STATE_DIR` so a
/// test can point the whole store somewhere disposable: the run's
/// [`crate::runtime::StateDir`] (a capture with no state dir of its own gets
/// a throwaway one, a unit test a per-process temp dir).
pub fn support_dir() -> PathBuf {
    crate::runtime::state_dir().path
}

/// How much the Baaz folder holds on disk, and of it the transcript store
/// with its search tables (docs/85 10.7, docs/87 18.8; Settings › Data).
/// Measured off the caller's thread at most once a minute; `None` until the
/// first measure lands, and always in a capture (a capture's folder is
/// throwaway and its size would change every shot).
pub fn storage_size_cached() -> Option<StorageSize> {
    static CACHE: std::sync::Mutex<(Option<StorageSize>, Option<std::time::Instant>)> = std::sync::Mutex::new((None, None));
    if crate::runtime::captures() {
        return None;
    }
    let mut cache = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let stale = cache.1.is_none_or(|at| at.elapsed() > std::time::Duration::from_secs(60));
    if stale {
        cache.1 = Some(std::time::Instant::now());
        let dir = support_dir();
        std::thread::spawn(move || {
            let measured = StorageSize { total: folder_bytes(&dir) + folder_bytes(&crate::worktrees::worktrees_root(&dir)), search: crate::transcripts::store_bytes(&dir) };
            CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0 = Some(measured);
        });
    }
    cache.0
}

/// What [`storage_size_cached`] measured, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageSize {
    /// Everything under the Baaz folder.
    pub total: u64,
    /// `transcript.db` (session words and the search tables) with its WAL.
    pub search: u64,
}

/// The bytes under `dir`, links not followed.
pub fn folder_bytes(dir: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => folder_bytes(&entry.path()),
            Ok(kind) if kind.is_file() => entry.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

/// `bytes` as a person reads a size: "982 MB", "1.2 GB", "40 KB".
pub fn human_bytes(bytes: u64) -> String {
    const KB: f64 = 1000.0;
    let b = bytes as f64;
    if b >= KB * KB * KB {
        format!("{:.1} GB", b / (KB * KB * KB))
    } else if b >= KB * KB {
        format!("{:.0} MB", b / (KB * KB))
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} bytes")
    }
}

/// Removes this capture's throwaway store as the capture ends. Tier V makes one
/// per shot, and 1,079 had piled up before this. Only ever the capture dir:
/// a capture with its own `BAAZ_STATE_DIR` and every real run are untouched.
pub fn remove_capture_state() {
    let state = crate::runtime::state_dir();
    if state.throwaway {
        let _ = std::fs::remove_dir_all(state.path);
    }
}

/// Removes the throwaway stores of captures that died before they could
/// (`baaz-capture-state-<pid>` whose pid is gone). Off the UI thread.
pub fn sweep_dead_capture_states() {
    let _ = std::thread::Builder::new().name("capture-state-sweep".into()).spawn(|| {
        sweep_dead_capture_states_in(&std::env::temp_dir(), |pid| {
            // SAFETY: signal 0 only checks that the process exists.
            let gone = unsafe { libc::kill(pid, 0) } != 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            !gone
        });
    });
}

fn sweep_dead_capture_states_in(temp: &std::path::Path, alive: impl Fn(i32) -> bool) {
    let Ok(entries) = std::fs::read_dir(temp) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.strip_prefix("baaz-capture-state-")) else { continue };
        let Ok(pid) = pid.parse::<i32>() else { continue };
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) && !alive(pid) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// `~/Library/Application Support/baaz` regardless of `BAAZ_STATE_DIR`:
/// the directory the real app writes, which a scripted run with its own state
/// dir still has to recognise as Baaz's own (the tier probe's throwaway
/// workspace lives there and is never a project to adopt).
pub fn default_support_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join("Library").join("Application Support").join("baaz")
}

/// What a store met that the person should hear about (docs/81 A F8, F9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreProblem {
    /// A file could not be parsed and was renamed aside. `restored` says
    /// whether its `.bak` was read in its place.
    SetAside { name: String, aside: PathBuf, restored: bool },
    /// A write failed; the file on disk is the previous one.
    WriteFailed { name: String, error: String },
    /// `baaz.db` would not open (a newer build's schema, a failed import,
    /// the disk): nothing is read or written this run.
    DatabaseUnavailable { error: String },
    /// `baaz.db` was damaged after Baaz did not quit cleanly, and the
    /// backup `from` was put in its place (docs/85 11.4).
    DatabaseRestored { from: String },
}

static PROBLEMS: std::sync::Mutex<Vec<StoreProblem>> = std::sync::Mutex::new(Vec::new());
static PROBLEM_WAKERS: std::sync::Mutex<Vec<futures::channel::mpsc::UnboundedSender<()>>> =
    std::sync::Mutex::new(Vec::new());

pub(crate) fn report(problem: StoreProblem) {
    crate::baaz_log!("store: {problem:?}");
    PROBLEMS.lock().unwrap_or_else(|p| p.into_inner()).push(problem);
    PROBLEM_WAKERS.lock().unwrap_or_else(|p| p.into_inner()).retain(|waker| waker.unbounded_send(()).is_ok());
}

/// Every problem reported since the last call, oldest first.
pub fn take_problems() -> Vec<StoreProblem> {
    std::mem::take(&mut *PROBLEMS.lock().unwrap_or_else(|p| p.into_inner()))
}

/// A channel that receives one message per reported problem, so the window
/// raises its toast when a background write fails. Problems reported before
/// the window subscribed wait in [`take_problems`].
pub fn problem_wake() -> futures::channel::mpsc::UnboundedReceiver<()> {
    let (sender, receiver) = futures::channel::mpsc::unbounded();
    PROBLEM_WAKERS.lock().unwrap_or_else(|p| p.into_inner()).push(sender);
    receiver
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `<path>.bak`: the previous good copy [`write_authored`] keeps.
pub fn backup_path(path: &std::path::Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

/// Write `bytes` to `path` through a sibling temporary file and a rename.
///
/// The parent directory is created if it is missing. The temporary name is
/// unique per call, so two writers of one path never share it; it is removed
/// when the write fails. The file and its directory are fsynced, so a crash
/// right after leaves either the old file or the new one. Blocking; call it
/// off the UI thread.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".tmp{}-{n}", std::process::id()));
    let temporary = PathBuf::from(name);
    let written = (|| {
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    if let Some(parent) = path.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

/// [`write_atomic`] for a store the person authored (names, pins, projects,
/// layout, tabs): the current file is kept as `<name>.bak` first, and a
/// failure is reported ([`StoreProblem::WriteFailed`]) as well as returned,
/// so the caller can leave its generation where it was.
pub fn write_authored(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(test)]
    WRITES_HERE.with(|count| count.set(count.get() + 1));
    if path.exists() {
        let backup = backup_path(path);
        let _ = std::fs::remove_file(&backup);
        // A hard link costs nothing and keeps the old inode once the rename
        // replaces `path`; a copy where links are refused.
        if std::fs::hard_link(path, &backup).is_err() {
            let _ = std::fs::copy(path, &backup);
        }
    }
    let result = write_atomic(path, bytes);
    if let Err(error) = &result {
        report(StoreProblem::WriteFailed { name: file_name(path), error: error.to_string() });
    }
    result
}

#[cfg(test)]
thread_local! {
    /// How many authored writes ran on this thread: a test's proof that a
    /// store wrote somewhere else.
    static WRITES_HERE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Parse a JSON file in the store, or the type's default.
///
/// A missing file is the default, quietly. A file that does not parse is
/// renamed to `<name>.corrupt-<unix secs>` — never overwritten — and
/// reported; its `.bak` is read in its place when that parses.
pub fn read_json<T: serde::de::DeserializeOwned + Default>(path: &std::path::Path) -> T {
    let parse = |text: &str| serde_json::from_str::<T>(text);
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return T::default(),
        Err(error) => {
            crate::baaz_log!("store: cannot read {}: {error}", path.display());
            return T::default();
        }
    };
    let error = match parse(&text) {
        Ok(value) => return value,
        Err(error) => error,
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or_default();
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".corrupt-{stamp}"));
    let aside = PathBuf::from(aside);
    crate::baaz_log!("store: {} does not parse ({error}); setting it aside", path.display());
    if std::fs::rename(path, &aside).is_err() {
        let _ = std::fs::copy(path, &aside);
    }
    let restored: Option<T> = std::fs::read_to_string(backup_path(path)).ok().and_then(|text| parse(&text).ok());
    report(StoreProblem::SetAside { name: file_name(path), aside, restored: restored.is_some() });
    restored.unwrap_or_default()
}

/// A field that falls back to its default when the stored value does not
/// parse (an enum variant a newer build added, a hand-edited slug), instead
/// of failing the whole file: `#[serde(default, deserialize_with =
/// "crate::store::lenient")]`.
pub fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    use serde::Deserialize as _;
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// One JSON file in the state directory, and the one way it is written
/// (docs/82 1.7, audit A R2).
///
/// Every store used to hand-roll its own ordering: a debounce epoch for
/// the pane state, another for the tabs, an in-flight counter for each
/// background writer the quit had to wait for, and three copies of a
/// generation check. One of them took its generation on the background
/// thread, after the snapshot, so a later snapshot could lose to an
/// earlier one (docs/81 A F10). A `JsonStore` owns all of that:
///
/// * [`Self::save`] / [`Self::save_soon`] take the generation and resolve
///   the path **when the snapshot is taken**, on the caller's thread, and
///   hand the value to the store's one writer thread. Newest wins: a
///   snapshot queued behind a newer one is never written.
/// * `save_soon` waits the store's delay first, so a burst (Files
///   navigation, tab titles) coalesces into one write.
/// * [`Self::write_now`] writes on the caller's thread, ordered against the
///   writer; [`Self::flush`] blocks until everything queued is on disk, and
///   [`flush_all`] does it for every store (the quit and window-close
///   durability point). [`Self::read`] sees a queued snapshot before the file.
/// * Writes go through [`write_authored`] (`.bak` first, a failure
///   reported). Reads use [`read_json`] and recover damaged files from a backup.
pub struct JsonStore<T> {
    /// The path under the state directory (`"tabs.json"`,
    /// `"Browser/tabs.json"`), resolved against [`support_dir`] per call so
    /// a run that names its own `BAAZ_STATE_DIR` is honoured.
    name: &'static str,
    /// How long [`Self::save_soon`] waits for more changes (750 ms unless
    /// the store says).
    delay: std::time::Duration,
    /// How the value becomes bytes (pretty JSON unless the store says).
    encode: fn(&T) -> Option<Vec<u8>>,
    /// The next snapshot's generation.
    next: std::sync::atomic::AtomicU64,
    queue: std::sync::Mutex<Queue<T>>,
    changed: std::sync::Condvar,
    registered: std::sync::OnceLock<()>,
}

struct Queue<T> {
    /// The newest snapshot not yet written, one per path. A store has one
    /// path in a run; tests point `BAAZ_STATE_DIR` at several, and one
    /// test's write must never stand for another's.
    pending: Vec<Pending<T>>,
    /// The newest generation on disk, per path.
    written: Vec<(PathBuf, u64)>,
    /// A writer was successfully started for this queue.
    running: bool,
    /// The writer holds a snapshot it took off the queue.
    writing: bool,
}

impl<T> Queue<T> {
    fn written(&self, path: &std::path::Path) -> u64 {
        self.written.iter().find(|(written, _)| written == path).map(|(_, generation)| *generation).unwrap_or(0)
    }

    fn mark_written(&mut self, path: &std::path::Path, generation: u64) {
        match self.written.iter_mut().find(|(written, _)| written == path) {
            Some((_, newest)) => *newest = (*newest).max(generation),
            None => self.written.push((path.to_owned(), generation)),
        }
    }
}

struct Pending<T> {
    generation: u64,
    path: PathBuf,
    value: T,
    /// Not before this instant ([`JsonStore::save_soon`]).
    due: std::time::Instant,
}

fn pretty<T: serde::Serialize>(value: &T) -> Option<Vec<u8>> {
    serde_json::to_vec_pretty(value).ok()
}

impl<T> JsonStore<T>
where
    T: serde::Serialize + serde::de::DeserializeOwned + Default + Clone + Send + 'static,
{
    /// A store for `name` under the state directory.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            delay: std::time::Duration::from_millis(750),
            encode: pretty::<T>,
            next: std::sync::atomic::AtomicU64::new(1),
            queue: std::sync::Mutex::new(Queue { pending: Vec::new(), written: Vec::new(), running: false, writing: false }),
            changed: std::sync::Condvar::new(),
            registered: std::sync::OnceLock::new(),
        }
    }

    /// How the value becomes bytes, for a store that keeps only part of it
    /// (`None` writes nothing).
    pub const fn with_encoding(mut self, encode: fn(&T) -> Option<Vec<u8>>) -> Self {
        self.encode = encode;
        self
    }

    /// The file's path now.
    pub fn path(&self) -> PathBuf {
        support_dir().join(self.name)
    }

    /// The stored value, or the default ([`read_json`]). A snapshot still
    /// queued for this file is newer than the file and is what comes back;
    /// one being written is waited for. Blocking.
    pub fn read(&self) -> T {
        let path = self.path();
        {
            let mut queue = self.lock();
            while queue.writing {
                queue = self.changed.wait(queue).unwrap_or_else(|p| p.into_inner());
            }
            if let Some(pending) = queue.pending.iter().find(|pending| pending.path == path) {
                return pending.value.clone();
            }
        }
        read_json(&path)
    }

    /// Queue `value` for the writer thread, written as soon as it gets to it.
    pub fn save(&'static self, value: T) {
        self.enqueue(value, std::time::Duration::ZERO);
    }

    /// Queue `value` to be written after the store's delay, unless a newer
    /// snapshot replaces it first. A change already waiting keeps its
    /// earlier due time, so a constant stream still lands every delay.
    pub fn save_soon(&'static self, value: T) {
        self.enqueue(value, self.delay);
    }

    /// Write `value` on this thread, ordered after every snapshot taken
    /// before it. Blocking.
    pub fn write_now(&self, value: &T) -> std::io::Result<()> {
        let generation = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let path = self.path();
        let mut queue = self.lock();
        while queue.writing {
            queue = self.changed.wait(queue).unwrap_or_else(|p| p.into_inner());
        }
        // A snapshot queued for this file is older than this one: drop it.
        queue.pending.retain(|pending| pending.path != path || pending.generation > generation);
        let result = self.write_bytes(&path, value);
        if result.is_ok() {
            queue.mark_written(&path, generation);
        }
        self.changed.notify_all();
        result
    }

    /// Block until every queued snapshot is on disk (or failed).
    pub fn flush(&self) {
        let mut queue = self.lock();
        let now = std::time::Instant::now();
        if !queue.running {
            // Thread creation failed. Quit owns the last chance to persist
            // this queue; ordinary saves can still retry starting a worker.
            for pending in std::mem::take(&mut queue.pending) {
                if pending.generation > queue.written(&pending.path) && self.write_bytes(&pending.path, &pending.value).is_ok() {
                    queue.mark_written(&pending.path, pending.generation);
                }
            }
            return;
        }
        for pending in &mut queue.pending {
            pending.due = now;
        }
        self.changed.notify_all();
        while !queue.pending.is_empty() || queue.writing {
            queue = self.changed.wait(queue).unwrap_or_else(|p| p.into_inner());
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue<T>> {
        self.queue.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_bytes(&self, path: &std::path::Path, value: &T) -> std::io::Result<()> {
        match (self.encode)(value) {
            Some(bytes) => write_authored(path, &bytes),
            None => Ok(()),
        }
    }

    fn enqueue(&'static self, value: T, wait: std::time::Duration) {
        let generation = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let path = self.path();
        let due = std::time::Instant::now() + wait;
        self.registered.get_or_init(|| {
            WRITERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(self);
        });
        {
            let mut queue = self.lock();
            match queue.pending.iter_mut().find(|pending| pending.path == path) {
                // Newest wins; a change already waiting keeps its due time.
                Some(older) => {
                    older.generation = generation;
                    older.value = value;
                    older.due = older.due.min(due);
                }
                None => queue.pending.push(Pending { generation, path, value, due }),
            }
            if !queue.running {
                queue.running = self.start_writer();
            }
            self.changed.notify_all();
        }
    }

    fn start_writer(&'static self) -> bool {
        let spawn = || std::thread::Builder::new()
            .name(format!("store:{}", self.name))
            .spawn(move || self.run_writer());
        #[cfg(test)]
        let spawn = || if FAIL_SPAWN.with(|fail| fail.replace(false)) {
            Err(std::io::Error::other("injected thread creation failure"))
        } else {
            spawn()
        };
        let spawned = spawn();
        if let Err(error) = spawned {
            crate::baaz_log!("store: no writer for {}: {error}", self.name);
            return false;
        }
        true
    }

    fn run_writer(&'static self) {
        let mut queue = self.lock();
        loop {
            let next = queue
                .pending
                .iter()
                .enumerate()
                .min_by_key(|(_, pending)| pending.due)
                .map(|(ix, pending)| (ix, pending.due));
            let Some((ix, due)) = next else {
                queue = self.changed.wait(queue).unwrap_or_else(|p| p.into_inner());
                continue;
            };
            let now = std::time::Instant::now();
            if due > now {
                queue = self.changed.wait_timeout(queue, due - now).unwrap_or_else(|p| p.into_inner()).0;
                continue;
            }
            let pending = queue.pending.remove(ix);
            if pending.generation <= queue.written(&pending.path) {
                self.changed.notify_all();
                continue;
            }
            queue.writing = true;
            drop(queue);
            let result = self.write_bytes(&pending.path, &pending.value);
            queue = self.lock();
            queue.writing = false;
            if result.is_ok() {
                queue.mark_written(&pending.path, pending.generation);
            }
            self.changed.notify_all();
        }
    }
}

/// A store reachable by [`flush_all`] after its first save.
trait Flush: Sync {
    fn flush(&self);
}

impl<T> Flush for JsonStore<T>
where
    T: serde::Serialize + serde::de::DeserializeOwned + Default + Clone + Send + 'static,
{
    fn flush(&self) {
        JsonStore::flush(self);
    }
}

/// Stores that have accepted saves, in registration order.
static WRITERS: std::sync::Mutex<Vec<&'static dyn Flush>> = std::sync::Mutex::new(Vec::new());

/// Block until every store's queued snapshot is on disk: the quit's and the
/// window close's durability point for the JSON files.
pub fn flush_all() {
    let writers = WRITERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    for store in writers {
        store.flush();
    }
}

/// Serializes the tests that point `BAAZ_STATE_DIR` at a temp dir: two
/// tests pointing it at two dirs at once would read each other's state.
///
/// Returns the guard directly, poison-tolerant on purpose: a test that
/// panics while holding the guard poisons a plain `Mutex`, and every later
/// `.lock().expect(..)` dies with `PoisonError` — a cascade, not a signal.
/// Recovering the guard keeps one test's failure from failing the suite.
#[cfg(any(test, feature = "test-support"))]
pub fn test_env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    // One thread may run several tests: let go of the last one's hold.
    HELD.with(|held| held.borrow_mut().take());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static HELD: std::cell::RefCell<Option<std::sync::MutexGuard<'static, ()>>> = const { std::cell::RefCell::new(None) };
}

/// Keep `guard` until the test's thread ends: a gpui test shuts its app down
/// after its last line, and what that writes (a layout, a tab list) must not
/// land in the directory the next test has just named.
#[cfg(any(test, feature = "test-support"))]
pub fn hold_test_env_until_the_test_ends(guard: std::sync::MutexGuard<'static, ()>) {
    HELD.with(|held| *held.borrow_mut() = Some(guard));
}

#[cfg(test)]
thread_local! {
    static FAIL_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_writer_start_leaves_quit_able_to_flush() {
        static PREF: JsonStore<Vec<u32>> = JsonStore::new("startup-failure.json");
        let (_lock, old, dir) = in_temp_state("writer-start");
        FAIL_SPAWN.with(|fail| fail.set(true));
        PREF.save(vec![1]);
        let (done, finished) = std::sync::mpsc::channel();
        let quit = std::thread::spawn(move || {
            flush_all();
            done.send(()).ok();
        });
        finished.recv_timeout(std::time::Duration::from_secs(2)).expect("quit is waiting for a nonexistent writer");
        quit.join().unwrap();
        assert_eq!(read_json::<Vec<u32>>(&PREF.path()), vec![1]);
        PREF.save(vec![2]);
        flush_all();
        assert_eq!(read_json::<Vec<u32>>(&PREF.path()), vec![2]);
        restore(old, dir);
    }

    static ORDERED: JsonStore<Vec<u32>> = JsonStore::new("ordered.json");

    fn in_temp_state(tag: &str) -> (std::sync::MutexGuard<'static, ()>, Option<std::ffi::OsString>, PathBuf) {
        let guard = test_env_lock();
        let old = std::env::var_os("BAAZ_STATE_DIR");
        let dir = std::env::temp_dir().join(format!("baaz-json-store-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("BAAZ_STATE_DIR", &dir);
        (guard, old, dir)
    }

    fn restore(old: Option<std::ffi::OsString>, dir: PathBuf) {
        match old {
            Some(value) => std::env::set_var("BAAZ_STATE_DIR", value),
            None => std::env::remove_var("BAAZ_STATE_DIR"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/81 A F10: a snapshot taken before a newer one never lands over
    /// it, however the writes are timed.
    #[test]
    fn an_older_snapshot_never_wins_the_file() {
        let (_guard, old, dir) = in_temp_state("order");
        ORDERED.save_soon(vec![1]);
        ORDERED.write_now(&vec![2]).expect("the newer snapshot writes");
        ORDERED.flush();
        assert_eq!(ORDERED.read(), vec![2], "the queued older snapshot was dropped");
        // Several quick saves coalesce; the newest lands.
        ORDERED.save_soon(vec![3]);
        ORDERED.save_soon(vec![4]);
        ORDERED.save(vec![5]);
        ORDERED.flush();
        assert_eq!(ORDERED.read(), vec![5]);
        restore(old, dir);
    }

    /// A delayed save lands on its own once the delay passes.
    #[test]
    fn a_delayed_save_lands_without_a_flush() {
        let (_guard, old, dir) = in_temp_state("delay");
        ORDERED.save_soon(vec![7]);
        assert!(!ORDERED.path().exists(), "nothing is written before the delay");
        // The file itself: a read would answer from the queue.
        let on_disk = || read_json::<Vec<u32>>(&ORDERED.path());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while on_disk() != vec![7] && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(on_disk(), vec![7]);
        restore(old, dir);
    }

    /// Two state directories (two tests, or a test and a capture) never
    /// stand for each other: a write to one does not drop the other's.
    #[test]
    fn each_file_keeps_its_own_order() {
        let (_guard, old, dir) = in_temp_state("paths-a");
        ORDERED.save_soon(vec![10]);
        let other = std::env::temp_dir().join(format!("baaz-json-store-paths-b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&other);
        std::env::set_var("BAAZ_STATE_DIR", &other);
        ORDERED.write_now(&vec![20]).expect("write");
        ORDERED.flush();
        assert_eq!(ORDERED.read(), vec![20]);
        std::env::set_var("BAAZ_STATE_DIR", &dir);
        assert_eq!(ORDERED.read(), vec![10], "the first directory's save still landed");
        let _ = std::fs::remove_dir_all(&other);
        restore(old, dir);
    }

    /// The preference stores (layout, projects, the last provider) write on
    /// their writer thread, never the caller's: a settings toggle, a divider
    /// drag's end or a project rename returns without an fsync. A read right
    /// after sees the newest value, and the quit's flush lands every file.
    #[test]
    fn preference_writes_leave_the_calling_thread() {
        let (_guard, old, dir) = in_temp_state("off-thread");
        let before = WRITES_HERE.with(std::cell::Cell::get);
        let mut layout = crate::layout::Layout::default();
        layout.summary_line = !layout.summary_line;
        crate::layout::write(&layout);
        let mut projects = crate::projects::Projects::default();
        projects.current = Some("a-project".to_owned());
        crate::projects::write(&projects);
        crate::providers::write_last_provider(crate::providers::ProviderId::Codex);
        assert_eq!(WRITES_HERE.with(std::cell::Cell::get), before, "no store wrote on the calling thread");
        assert_eq!(crate::layout::read().summary_line, layout.summary_line, "a read sees the queued layout");
        assert_eq!(crate::projects::read(), projects, "and the queued projects");
        assert_eq!(crate::providers::read_last_provider(), Some(crate::providers::ProviderId::Codex));
        flush_all();
        for name in ["layout.json", "projects.json", "provider.json"] {
            assert!(dir.join(name).exists(), "{name} is on disk after the flush");
        }
        assert_eq!(read_json::<crate::projects::Projects>(&dir.join("projects.json")), projects);
        restore(old, dir);
    }

    #[test]
    fn a_rename_replaces_the_previous_contents_and_leaves_no_temporary() {
        let dir = std::env::temp_dir().join(format!("baaz-store-{}", std::process::id()));
        let path = dir.join("thing.json");
        write_atomic(&path, b"{\"a\":1}").expect("first write");
        write_atomic(&path, b"{\"a\":2}").expect("second write");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"a\":2}");
        let leftovers = std::fs::read_dir(&dir).unwrap().filter_map(Result::ok).count();
        assert_eq!(leftovers, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/81 A F8: a damaged file is set aside, never overwritten, and
    /// reported; with no `.bak` the read is the default.
    #[test]
    fn an_unparseable_file_is_set_aside_and_reported() {
        let _guard = test_env_lock();
        let dir = std::env::temp_dir().join(format!("baaz-store-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("thing.json");
        write_atomic(&path, b"{\"a\": 1, \"trunc").expect("write");
        let _ = take_problems();
        assert_eq!(read_json::<serde_json::Map<String, serde_json::Value>>(&path).len(), 0);
        assert!(!path.exists(), "the damaged file is moved, so no later write can replace it");
        let aside: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("thing.json.corrupt-"))
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(std::fs::read(aside[0].path()).unwrap(), b"{\"a\": 1, \"trunc");
        let problems = take_problems();
        assert!(
            problems.iter().any(|p| matches!(p, StoreProblem::SetAside { name, restored: false, .. } if name == "thing.json")),
            "{problems:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The last good copy is read when the file is damaged.
    #[test]
    fn a_damaged_file_falls_back_to_its_backup() {
        let _guard = test_env_lock();
        let dir = std::env::temp_dir().join(format!("baaz-store-bak-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("kept.json");
        write_authored(&path, b"{\"a\":1}").expect("first");
        write_authored(&path, b"{\"a\":2}").expect("second");
        assert_eq!(std::fs::read(backup_path(&path)).unwrap(), b"{\"a\":1}", "one .bak: the previous write");
        std::fs::write(&path, b"").expect("truncate");
        let back: serde_json::Map<String, serde_json::Value> = read_json(&path);
        assert_eq!(back.get("a"), Some(&serde_json::json!(1)), "read from the .bak");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/81 A F9: a failed write returns its error, leaves no temporary
    /// and is reported.
    #[test]
    fn a_failed_write_is_reported_and_leaves_no_temporary() {
        let _guard = test_env_lock();
        let dir = std::env::temp_dir().join(format!("baaz-store-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // A directory where the file should be: the rename fails.
        let path = dir.join("blocked.json");
        std::fs::create_dir_all(path.join("inside")).expect("seed");
        let _ = take_problems();
        assert!(write_authored(&path, b"{}").is_err());
        let names: Vec<String> =
            std::fs::read_dir(&dir).unwrap().filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(names.iter().all(|name| !name.contains(".tmp")), "{names:?}");
        assert!(take_problems().iter().any(|p| matches!(p, StoreProblem::WriteFailed { name, .. } if name == "blocked.json")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A test that panics while holding the env lock must not fail every
    /// later env-guarded test with `PoisonError`: the lock recovers, so one
    /// failure stays one failure instead of cascading across the suite.
    #[test]
    fn a_panicking_test_does_not_poison_the_next_tests_lock() {
        let probe = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = super::test_env_lock();
            panic!("a failing test panics while holding the env lock");
        }));
        assert!(probe.is_err(), "the probe must really panic while holding the lock");
        // The next acquisition recovers instead of dying with PoisonError.
        let _guard = super::test_env_lock();
    }
}

#[cfg(test)]
mod isolation_tests {
    /// Without `BAAZ_STATE_DIR`, a test build's store is a temp dir, never
    /// `~/Library/Application Support/baaz`.
    #[test]
    fn an_unset_state_dir_never_resolves_to_the_real_support_dir_in_tests() {
        let _guard = super::test_env_lock();
        let old = std::env::var_os("BAAZ_STATE_DIR");
        std::env::remove_var("BAAZ_STATE_DIR");
        let dir = super::support_dir();
        if let Some(value) = old {
            std::env::set_var("BAAZ_STATE_DIR", value);
        }
        assert_ne!(dir, super::default_support_dir());
        assert!(dir.starts_with(std::env::temp_dir()), "{dir:?}");
    }

    #[test]
    fn only_dead_capture_states_are_swept() {
        let temp = std::env::temp_dir().join(format!("baaz-capsweep-{}", std::process::id()));
        for name in ["baaz-capture-state-111", "baaz-capture-state-222", "baaz-capture-state-x", "baaz-other-111"] {
            std::fs::create_dir_all(temp.join(name)).unwrap();
        }
        super::sweep_dead_capture_states_in(&temp, |pid| pid == 222);
        assert!(!temp.join("baaz-capture-state-111").exists(), "dead");
        assert!(temp.join("baaz-capture-state-222").exists(), "alive");
        assert!(temp.join("baaz-capture-state-x").exists(), "not a pid");
        assert!(temp.join("baaz-other-111").exists(), "not ours");
        let _ = std::fs::remove_dir_all(&temp);
    }
}
