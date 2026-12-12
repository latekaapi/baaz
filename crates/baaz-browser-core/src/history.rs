//! R4 `browser.db`: the person's browsing history, with the words
//! of pages they stayed on, searched by the Field.
//!
//! One SQLite file at `$BAAZ_STATE_DIR/Browser/browser.db`; captures and
//! tests (`BAAZ_DETERMINISTIC=1`) get an in-memory one, so a probe run never
//! reads or writes the owner's history.
//!
//! What is recorded, and what never is:
//! - only the person's own tabs: a session's (agent's) tabs never reach
//!   history ([`Recorder`] takes the owner);
//! - only `http(s)` pages: `about:`, `chrome:`, `file:`, `data:` never;
//! - never a site on the exclusion list (Settings › Browser › Your data), and
//!   adding a site there forgets what was already kept of it;
//! - page words only after the page stayed shown [`DWELL_MS`] (10 s);
//! - history older than [`KEEP_DAYS`] is pruned at open.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};

/// The thread flags and the assert every `BrowserDb` call makes: SQLite
/// never runs on the UI thread outside a worker job (the app's
/// `BrowserData` worker). One assert for every SQLite file Baaz keeps, owned
/// by `baaz.db`'s module ([`baaz_core::db::check_off_ui`]).
pub use baaz_core::db::{check_off_ui, IN_JOB, UI_THREAD};

/// Page words are kept once a page has been shown this long.
pub const DWELL_MS: u64 = 10_000;
/// History is kept this many days.
pub const KEEP_DAYS: u64 = 90;
/// The most of a page's words kept for search.
const TEXT_CAP: usize = 64 * 1024;
const DAY_MS: u64 = 86_400_000;

/// `$BAAZ_STATE_DIR/Browser/browser.db`.
pub fn path() -> PathBuf {
    crate::store::support_dir().join("Browser").join("browser.db")
}

/// One remembered page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    pub url: String,
    pub title: String,
    /// Last visit, ms since the epoch.
    pub last_ms: u64,
    pub count: u64,
    /// The line of the page's words that matched, when the match was in its
    /// words rather than its title or address.
    pub snippet: Option<String>,
}

/// The history store: one connection, owned by the `BrowserData` worker
/// (the app's `browser::data`), which runs every call here on the background
/// executor — never on the UI thread (each call asserts it, see
/// [`crate::history::check_off_ui`]). A failed write is logged and dropped,
/// never surfaced.
pub struct BrowserDb {
    conn: Connection,
}

/// Where the [`Recorder`] writes a visit and a late title: the store itself
/// (tests, and the worker), or the `BrowserData` writer that queues them to
/// the worker.
pub trait HistorySink {
    fn record_visit(&self, url: &str, title: &str, now: u64);
    fn set_title(&self, url: &str, title: &str);
}

impl HistorySink for BrowserDb {
    fn record_visit(&self, url: &str, title: &str, now: u64) {
        BrowserDb::record_visit(self, url, title, now);
    }

    fn set_title(&self, url: &str, title: &str) {
        if let Err(error) = BrowserDb::set_title(self, url, title) {
            crate::baaz_log!("browser.db: title not stored ({error})");
        }
    }
}

/// Whether a URL may enter history at all (scheme only; exclusions are
/// checked against the store).
pub fn recordable(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

/// A URL's host, lower-cased, without `www.`: what the exclusion list holds.
pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
    let host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
    host.strip_prefix("www.").unwrap_or(&host).to_owned()
}

/// Whether `host` falls under the excluded `site` (the site itself or a
/// subdomain of it).
fn host_matches(host: &str, site: &str) -> bool {
    host == site || host.ends_with(&format!(".{site}"))
}

/// The query as FTS5 prefix terms: every word quoted (so `-`, `:` and
/// quotes in it are literal) and prefixed. `None` when nothing is left.
fn fts_query(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|term| !term.is_empty())
        .map(|term| format!("\"{}\"*", term.replace('"', "")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

impl BrowserDb {
    /// The owner's store, or an in-memory one under captures and tests and
    /// when the file cannot be opened (then nothing persists this run).
    pub fn open() -> Self {
        if crate::runtime::browser_backend().in_memory() || cfg!(any(test, feature = "test-support")) {
            return Self::memory();
        }
        match Self::open_at(&path()) {
            Ok(db) => db,
            Err(error) => {
                crate::baaz_log!("browser.db: cannot open ({error}); history is off this run");
                Self::memory()
            }
        }
    }

    pub fn memory() -> Self {
        Self::open_at(Path::new(":memory:")).expect("an in-memory browser.db always opens")
    }

    pub fn open_at(path: &Path) -> Result<Self, rusqlite::Error> {
        crate::history::check_off_ui("browser.db open");
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let conn = Connection::open(path)?;
        // a new browser.db gives freed pages back
        // (`auto_vacuum` takes effect only before the first table, so a file
        // made earlier keeps 0 until a migration rebuilds it), and the WAL is
        // cut back after a checkpoint.
        let _ = conn.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; PRAGMA journal_size_limit=8388608;");
        let _ = conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()));
        conn.execute_batch(
            "PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE IF NOT EXISTS visits(
                 url TEXT PRIMARY KEY,
                 title TEXT NOT NULL DEFAULT '',
                 host TEXT NOT NULL DEFAULT '',
                 first_ms INTEGER NOT NULL,
                 last_ms INTEGER NOT NULL,
                 count INTEGER NOT NULL DEFAULT 1,
                 source TEXT NOT NULL DEFAULT 'baaz');
             CREATE INDEX IF NOT EXISTS visits_last ON visits(last_ms DESC);
             CREATE INDEX IF NOT EXISTS visits_host ON visits(host);
             CREATE VIRTUAL TABLE IF NOT EXISTS pages_fts USING fts5(url UNINDEXED, title, body);
             CREATE TABLE IF NOT EXISTS excluded(host TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS site_settings(
                 origin TEXT NOT NULL,
                 key TEXT NOT NULL,
                 value TEXT NOT NULL,
                 PRIMARY KEY(origin, key));",
        )?;
        let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
        super::bookmarks::ensure_schema(&conn)?;
        let db = Self { conn };
        db.prune(crate::tabs::history_now_ms());
        Ok(db)
    }

    /// The connection, for the tables that share the file (bookmarks).
    pub fn conn(&self) -> &Connection {
        self.c()
    }

    /// The connection, after the off-the-UI-thread check.
    fn c(&self) -> &Connection {
        crate::history::check_off_ui("browser.db");
        &self.conn
    }

    fn excluded_host(&self, host: &str) -> bool {
        self.excluded().iter().any(|site| host_matches(host, site))
    }

    /// The sites history never records, sorted.
    pub fn excluded(&self) -> Vec<String> {
        let Ok(mut stmt) = self.c().prepare_cached("SELECT host FROM excluded ORDER BY host") else {
            return Vec::new();
        };
        stmt.query_map([], |row| row.get::<_, String>(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    /// Never record `site` again, and forget what is kept of it. An `Err`
    /// is the first write that failed; what came before it stays written.
    pub fn exclude(&self, site: &str) -> rusqlite::Result<()> {
        let site = host_of(site);
        if site.is_empty() {
            return Ok(());
        }
        let pattern = format!("%.{site}");
        self.c().execute("INSERT OR IGNORE INTO excluded(host) VALUES (?1)", params![site])?;
        let urls: Vec<String> = self
            .c()
            .prepare("SELECT url FROM visits WHERE host = ?1 OR host LIKE ?2")
            .and_then(|mut stmt| {
                stmt.query_map(params![site, pattern], |row| row.get::<_, String>(0)).map(|rows| rows.flatten().collect())
            })?;
        for url in urls {
            self.remove(&url)?;
        }
        Ok(())
    }

    /// Record `site` again.
    pub fn include(&self, site: &str) -> rusqlite::Result<()> {
        self.c().execute("DELETE FROM excluded WHERE host = ?1", params![host_of(site)]).map(drop)
    }

    /// A visit to `url`: a new row, or one more visit to a known page.
    /// Returns whether anything was written.
    pub fn record_visit(&self, url: &str, title: &str, now: u64) -> bool {
        if !recordable(url) {
            return false;
        }
        let host = host_of(url);
        if self.excluded_host(&host) {
            return false;
        }
        let result = self.c().execute(
            "INSERT INTO visits(url, title, host, first_ms, last_ms, count) VALUES (?1, ?2, ?3, ?4, ?4, 1)
             ON CONFLICT(url) DO UPDATE SET
                 last_ms = excluded.last_ms,
                 count = count + 1,
                 title = CASE WHEN excluded.title = '' THEN title ELSE excluded.title END",
            params![url, title, host, now as i64],
        );
        if let Err(error) = &result {
            crate::baaz_log!("browser.db: visit not recorded ({error})");
        }
        result.is_ok()
    }

    /// A known page's title arrived (or changed) after its visit.
    pub fn set_title(&self, url: &str, title: &str) -> rusqlite::Result<()> {
        if title.is_empty() {
            return Ok(());
        }
        self.c().execute("UPDATE visits SET title = ?2 WHERE url = ?1", params![url, title]).map(drop)
    }

    /// Keep a page's words for search (after the dwell). Only a page already
    /// in history: an excluded site never had a row.
    pub fn set_text(&self, url: &str, title: &str, text: &str) -> rusqlite::Result<()> {
        let known: bool = self
            .c()
            .query_row("SELECT 1 FROM visits WHERE url = ?1", params![url], |_| Ok(true))
            .optional()?
            .unwrap_or(false);
        if !known {
            return Ok(());
        }
        let mut body: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if body.len() > TEXT_CAP {
            let mut cut = TEXT_CAP;
            while !body.is_char_boundary(cut) {
                cut -= 1;
            }
            body.truncate(cut);
        }
        self.c().execute("DELETE FROM pages_fts WHERE url = ?1", params![url])?;
        self.c()
            .execute("INSERT INTO pages_fts(url, title, body) VALUES (?1, ?2, ?3)", params![url, title, body])
            .map(drop)
    }

    /// Forget one page.
    pub fn remove(&self, url: &str) -> rusqlite::Result<()> {
        self.c().execute("DELETE FROM visits WHERE url = ?1", params![url])?;
        self.c().execute("DELETE FROM pages_fts WHERE url = ?1", params![url]).map(drop)
    }

    /// Forget everything visited since `since_ms` (0: all history), all or
    /// nothing: one transaction, so an `Err` (a locked or read-only file)
    /// leaves history exactly as it was, and the caller must say so — the
    /// person asked for their history to go (N-01).
    pub fn clear_since(&self, since_ms: u64) -> rusqlite::Result<()> {
        let since = since_ms as i64;
        self.c().execute_batch("BEGIN IMMEDIATE")?;
        let result = if since_ms == 0 {
            self.c().execute_batch("DELETE FROM visits; DELETE FROM pages_fts;")
        } else {
            self.c()
                .execute("DELETE FROM pages_fts WHERE url IN (SELECT url FROM visits WHERE last_ms >= ?1)", params![since])
                .and_then(|_| self.c().execute("DELETE FROM visits WHERE last_ms >= ?1", params![since]))
                .map(drop)
        };
        match result.and_then(|()| self.c().execute_batch("COMMIT")) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = self.c().execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// How many pages history holds.
    // Public since the browser core split; a count from
    // SQL, never a collection, so no `is_empty` beside it.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> u64 {
        self.c().query_row("SELECT count(*) FROM visits", [], |row| row.get::<_, i64>(0)).unwrap_or(0) as u64
    }

    /// Drop pages older than [`KEEP_DAYS`]. Best effort at open: a failure
    /// is logged and the old pages stay until the next open.
    fn prune(&self, now: u64) {
        let cutoff = now.saturating_sub(KEEP_DAYS * DAY_MS) as i64;
        let result = self
            .c()
            .execute("DELETE FROM pages_fts WHERE url IN (SELECT url FROM visits WHERE last_ms < ?1)", params![cutoff])
            .and_then(|_| self.c().execute("DELETE FROM visits WHERE last_ms < ?1", params![cutoff]));
        if let Err(error) = result {
            crate::baaz_log!("browser.db: old history not pruned ({error})");
        }
    }

    /// Every site's stored settings ([`crate::sites`]).
    pub fn site_settings(&self) -> crate::sites::SiteSettings {
        let rows: Vec<(String, String, String)> = self
            .c()
            .prepare_cached("SELECT origin, key, value FROM site_settings ORDER BY origin, key")
            .and_then(|mut stmt| {
                stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).map(|rows| rows.flatten().collect())
            })
            .unwrap_or_default();
        crate::sites::SiteSettings::from_rows(rows)
    }

    /// Store (`Some`) or clear (`None`) one site setting.
    pub fn set_site(&self, origin: &str, key: &str, value: Option<&str>) -> rusqlite::Result<()> {
        let result = match value {
            Some(value) => self.c().execute(
                "INSERT INTO site_settings(origin, key, value) VALUES (?1, ?2, ?3)
                 ON CONFLICT(origin, key) DO UPDATE SET value = excluded.value",
                params![origin, key, value],
            ),
            None => self.c().execute("DELETE FROM site_settings WHERE origin = ?1 AND key = ?2", params![origin, key]),
        };
        result.map(drop)
    }

    /// Forget every setting stored for `origin`.
    pub fn clear_site(&self, origin: &str) -> rusqlite::Result<()> {
        self.c().execute("DELETE FROM site_settings WHERE origin = ?1", params![origin]).map(drop)
    }

    /// The History page's rows: the newest pages first, or with a `query`
    /// the pages whose title or address match it, newest first. At most
    /// `limit`.
    pub fn history_page(&self, query: &str, limit: usize) -> Vec<Visit> {
        let q = query.trim();
        if q.is_empty() {
            return self.recent(limit);
        }
        let like = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        self.c()
            .prepare_cached(
                "SELECT url, title, last_ms, count FROM visits
                 WHERE title LIKE ?1 ESCAPE '\\' OR url LIKE ?1 ESCAPE '\\'
                 ORDER BY last_ms DESC LIMIT ?2",
            )
            .and_then(|mut stmt| stmt.query_map(params![like, limit as i64], visit_row).map(|rows| rows.flatten().collect()))
            .unwrap_or_default()
    }

    /// The most recent pages, newest first.
    pub fn recent(&self, limit: usize) -> Vec<Visit> {
        let Ok(mut stmt) =
            self.c().prepare_cached("SELECT url, title, last_ms, count FROM visits ORDER BY last_ms DESC LIMIT ?1")
        else {
            return Vec::new();
        };
        stmt.query_map(params![limit as i64], visit_row)
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    /// Pages matching `query`: by title or address first (newest, then most
    /// visited), then pages whose words match, each with the matching line.
    /// At most `limit` rows, no page twice.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Visit> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let like = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let mut out: Vec<Visit> = self
            .c()
            .prepare_cached(
                "SELECT url, title, last_ms, count FROM visits
                 WHERE title LIKE ?1 ESCAPE '\\' OR url LIKE ?1 ESCAPE '\\'
                 ORDER BY last_ms DESC LIMIT ?2",
            )
            .and_then(|mut stmt| stmt.query_map(params![like, limit as i64], visit_row).map(|rows| rows.flatten().collect()))
            .unwrap_or_default();
        if out.len() < limit {
            if let Some(fts) = fts_query(q) {
                let words: Vec<Visit> = self
                    .c()
                    .prepare_cached(
                        "SELECT v.url, v.title, v.last_ms, v.count,
                                snippet(pages_fts, 2, '', '', '…', 12)
                         FROM pages_fts JOIN visits v ON v.url = pages_fts.url
                         WHERE pages_fts MATCH ?1 ORDER BY rank LIMIT ?2",
                    )
                    .and_then(|mut stmt| {
                        stmt.query_map(params![fts, limit as i64], |row| {
                            let mut visit = visit_row(row)?;
                            visit.snippet = row.get::<_, String>(4).ok().filter(|s| !s.is_empty());
                            Ok(visit)
                        })
                        .map(|rows| rows.flatten().collect())
                    })
                    .unwrap_or_default();
                for visit in words {
                    if out.len() >= limit {
                        break;
                    }
                    if !out.iter().any(|seen| seen.url == visit.url) {
                        out.push(visit);
                    }
                }
            }
        }
        out
    }
}

fn visit_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Visit> {
    Ok(Visit {
        url: row.get(0)?,
        title: row.get(1)?,
        last_ms: row.get::<_, i64>(2)? as u64,
        count: row.get::<_, i64>(3)? as u64,
        snippet: None,
    })
}

/// The History page's day groups: `visits` (newest first) under a
/// heading each — `Today`, `Yesterday`, else the date `local_date` names
/// for the visit's day — in order. `offset_ms` is the local time zone's
/// offset from UTC, so a day starts at local midnight.
pub fn by_day(visits: Vec<Visit>, now_ms: u64, offset_ms: i64, local_date: impl Fn(u64) -> String) -> Vec<(String, Vec<Visit>)> {
    let day = |ms: u64| (ms as i64 + offset_ms).div_euclid(DAY_MS as i64);
    let today = day(now_ms);
    let mut out: Vec<(i64, String, Vec<Visit>)> = Vec::new();
    for visit in visits {
        let key = day(visit.last_ms);
        match out.last_mut() {
            Some((last, _, rows)) if *last == key => rows.push(visit),
            _ => {
                let heading = match today - key {
                    0 => String::from("Today"),
                    1 => String::from("Yesterday"),
                    _ => local_date(visit.last_ms),
                };
                out.push((key, heading, vec![visit]));
            }
        }
    }
    out.into_iter().map(|(_, heading, rows)| (heading, rows)).collect()
}

/// What each live tab is doing, for history: the URL last recorded and
/// since when it has been shown, so a page is recorded once per visit and
/// its words once per dwell.
#[derive(Default)]
pub struct Recorder {
    seen: std::collections::HashMap<crate::tabs::TabId, Seen>,
}

#[derive(Clone, Debug, Default)]
struct Seen {
    url: String,
    title: String,
    /// When this tab started showing `url` in front, if it is in front.
    shown_since: Option<u64>,
    /// Whether the page's words were asked for on this visit.
    text_asked: bool,
}

/// What the recorder wants done after looking at one tab.
#[derive(Debug, PartialEq, Eq)]
pub enum Note {
    Nothing,
    /// Ask the page for its words now.
    WantText,
}

impl Recorder {
    /// One tab, as the page reconcile sees it: record a new visit, a late title (into
    /// `db`: the store, or the worker's queue), and say when the words are
    /// due. `person` is false for a session's tab,
    /// which is never recorded. `shown` is whether it is the page in front.
    #[allow(clippy::too_many_arguments)]
    pub fn observe(
        &mut self,
        db: &dyn HistorySink,
        id: crate::tabs::TabId,
        person: bool,
        url: &str,
        title: &str,
        shown: bool,
        now: u64,
    ) -> Note {
        if !person || !recordable(url) {
            self.seen.remove(&id);
            return Note::Nothing;
        }
        // The blank document's "about:blank" is no title for this page.
        let title = crate::tabs::page_title(url, title);
        let seen = self.seen.entry(id).or_default();
        if seen.url != url {
            *seen = Seen { url: url.to_owned(), title: title.to_owned(), shown_since: None, text_asked: false };
            db.record_visit(url, title, now);
        } else if seen.title != title && !title.is_empty() {
            seen.title = title.to_owned();
            db.set_title(url, title);
        }
        match (shown, seen.shown_since) {
            (false, _) => seen.shown_since = None,
            (true, None) => seen.shown_since = Some(now),
            (true, Some(since)) if !seen.text_asked && now.saturating_sub(since) >= DWELL_MS => {
                // Every dwelt visit refreshes the words: pages change.
                seen.text_asked = true;
                return Note::WantText;
            }
            _ => {}
        }
        Note::Nothing
    }

    /// Drop tabs that no longer exist.
    pub fn retain(&mut self, live: impl Fn(crate::tabs::TabId) -> bool) {
        self.seen.retain(|id, _| live(*id));
    }

    /// The URL a tab is recorded at, to check a late answer still belongs.
    pub fn url_of(&self, id: crate::tabs::TabId) -> Option<&str> {
        self.seen.get(&id).map(|seen| seen.url.as_str())
    }
}

/// The script that reads a page's words for history.
pub const PAGE_TEXT_JS: &str = "return (document.body && document.body.innerText || '').slice(0, 200000)";

#[cfg(test)]
mod tests {
    use super::*;

    /// a site's answers and zoom go in and come back out of
    /// the file, and clearing a site forgets only that site.
    #[test]
    fn site_settings_round_trip_through_the_file() {
        let dir = std::env::temp_dir().join(format!("baaz-site-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("browser.db");
        {
            let db = BrowserDb::open_at(&path).unwrap();
            db.set_site("https://cam.example", "camera", Some("allow")).unwrap();
            db.set_site("https://cam.example", "microphone", Some("block")).unwrap();
            db.set_site("https://cam.example", crate::sites::ZOOM_KEY, Some("125")).unwrap();
            db.set_site("https://other.example", "notifications", Some("block")).unwrap();
            db.set_site("https://cam.example", "camera", Some("block")).unwrap();
        }
        let db = BrowserDb::open_at(&path).unwrap();
        let sites = db.site_settings();
        assert_eq!(sites.answer("https://cam.example", "camera"), Some(crate::sites::Answer::Block), "the last answer wins");
        assert_eq!(sites.zoom("https://cam.example"), Some(125));
        assert_eq!(sites.origins(), vec!["https://cam.example", "https://other.example"]);
        db.set_site("https://cam.example", "microphone", None).unwrap();
        db.clear_site("https://other.example").unwrap();
        let sites = db.site_settings();
        assert_eq!(sites.answer("https://cam.example", "microphone"), None);
        assert_eq!(sites.origins(), vec!["https://cam.example"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The History page: newest first, a query narrows by title or address,
    /// and the rows group by local day.
    #[test]
    fn the_history_page_lists_newest_first_and_groups_by_day() {
        let db = BrowserDb::memory();
        let now = 10 * DAY_MS + 12 * 3_600_000;
        db.record_visit("https://a.example/", "Alpha", now - 60_000);
        db.record_visit("https://b.example/", "Beta", now - DAY_MS);
        db.record_visit("https://c.example/", "Gamma notes", now - 3 * DAY_MS);
        let rows = db.history_page("", 50);
        assert_eq!(rows.iter().map(|v| v.title.as_str()).collect::<Vec<_>>(), ["Alpha", "Beta", "Gamma notes"]);
        assert_eq!(db.history_page("gamma", 50).len(), 1);
        assert_eq!(db.history_page("b.example", 50)[0].title, "Beta");
        let days = by_day(rows, now, 0, |_| String::from("7 Jan"));
        let headings: Vec<&str> = days.iter().map(|(h, _)| h.as_str()).collect();
        assert_eq!(headings, ["Today", "Yesterday", "7 Jan"]);
        db.remove("https://b.example/").unwrap();
        assert_eq!(db.history_page("", 50).len(), 2, "one entry deleted");
    }

    const T0: u64 = 1_800_000_000_000;

    #[test]
    fn a_visit_is_recorded_once_and_counted() {
        let db = BrowserDb::memory();
        assert!(db.record_visit("https://rust-lang.org/learn", "Learn Rust", T0));
        assert!(db.record_visit("https://rust-lang.org/learn", "", T0 + 5));
        let rows = db.recent(10);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].count, 2);
        assert_eq!(rows[0].title, "Learn Rust", "an empty later title keeps the known one");
        assert_eq!(rows[0].last_ms, T0 + 5);
    }

    #[test]
    fn only_web_pages_enter_history() {
        let db = BrowserDb::memory();
        for url in ["about:blank", "chrome://settings", "file:///tmp/a.html", "data:text/html,hi", ""] {
            assert!(!db.record_visit(url, "x", T0), "{url} must not be recorded");
        }
        assert_eq!(db.len(), 0);
    }

    #[test]
    fn an_excluded_site_is_never_recorded_and_its_past_is_forgotten() {
        let db = BrowserDb::memory();
        db.record_visit("https://mail.bank.example/inbox", "Inbox", T0);
        db.record_visit("https://bank.example/", "Bank", T0);
        db.record_visit("https://other.example/", "Other", T0);
        db.set_text("https://bank.example/", "Bank", "balance statement").unwrap();
        db.exclude("https://www.bank.example/login").unwrap();
        assert_eq!(db.excluded(), vec!["bank.example".to_owned()]);
        assert_eq!(db.recent(10).iter().map(|v| v.url.as_str()).collect::<Vec<_>>(), vec!["https://other.example/"]);
        assert!(db.search("balance", 5).is_empty(), "the words went too");
        assert!(!db.record_visit("https://bank.example/again", "x", T0 + 1));
        db.include("bank.example").unwrap();
        assert!(db.record_visit("https://bank.example/again", "x", T0 + 2));
    }

    #[test]
    fn search_finds_titles_and_addresses_then_words_with_the_line() {
        let db = BrowserDb::memory();
        db.record_visit("https://tokio.rs/tokio/tutorial/spawning", "Tokio tutorial · Spawning", T0);
        db.record_visit("https://without.boats/blog/pin/", "Pin and suffering", T0 + 10);
        db.set_text(
            "https://without.boats/blog/pin/",
            "Pin and suffering",
            "Long text. Self-referential futures in Rust need Pin to stay put. More text follows here.",
        ).unwrap();
        let hits = db.search("tokio", 5);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.is_none(), "a title match has no words line");
        let hits = db.search("rust", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://without.boats/blog/pin/");
        assert!(hits[0].snippet.as_deref().unwrap_or("").contains("Rust"), "{:?}", hits[0].snippet);
        assert!(db.search("referen", 5).iter().any(|v| v.url.contains("boats")), "prefix match on words");
        assert!(db.search("\"; DROP TABLE visits; --", 5).is_empty(), "quotes are literal");
        assert_eq!(db.len(), 2);
        assert!(db.search("100%", 5).is_empty(), "% is literal");
    }

    #[test]
    fn words_are_kept_only_for_pages_in_history() {
        let db = BrowserDb::memory();
        db.set_text("https://never.example/", "x", "secret words").unwrap();
        assert!(db.search("secret", 5).is_empty());
    }

    #[test]
    fn old_history_is_pruned_and_clear_forgets() {
        let path = std::env::temp_dir().join(format!("baaz-browserdb-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let db = BrowserDb::open_at(&path).unwrap();
            db.record_visit("https://old.example/", "Old", 1);
            db.record_visit("https://new.example/", "New", crate::tabs::now_ms());
        }
        let db = BrowserDb::open_at(&path).unwrap();
        assert_eq!(db.recent(10).len(), 1, "a 90-day-old page is gone at open");
        db.clear_since(0).unwrap();
        assert_eq!(db.len(), 0);
        let _ = std::fs::remove_file(&path);
    }

    /// N-01: a clear the file refuses is an `Err`, and history is exactly as
    /// it was — never "cleared" with the pages still there.
    #[test]
    fn a_clear_the_file_refuses_is_an_error_and_keeps_history() {
        // Read-only: every write refused.
        let db = BrowserDb::memory();
        db.record_visit("https://a.example/", "A", crate::tabs::now_ms());
        db.set_text("https://a.example/", "A", "kept words").unwrap();
        db.conn().execute_batch("PRAGMA query_only = 1").unwrap();
        assert!(db.clear_since(0).is_err(), "a read-only file cannot clear");
        assert!(db.clear_since(1).is_err(), "nor clear a range");
        assert_eq!(db.len(), 1, "the page is still there");
        assert_eq!(db.search("kept", 5).len(), 1, "and so are its words");

        // Locked: another connection holds the write lock past the timeout.
        let path = std::env::temp_dir().join(format!("baaz-browserdb-locked-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = BrowserDb::open_at(&path).unwrap();
        db.record_visit("https://b.example/", "B", crate::tabs::now_ms());
        db.conn().busy_timeout(std::time::Duration::from_millis(50)).unwrap();
        let other = Connection::open(&path).unwrap();
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();
        assert!(db.clear_since(0).is_err(), "a locked file cannot clear");
        other.execute_batch("ROLLBACK").unwrap();
        assert_eq!(db.len(), 1, "the page is still there");
        db.clear_since(0).unwrap();
        assert_eq!(db.len(), 0, "and once the lock is gone the clear goes through");
        drop(other);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_recorder_records_person_tabs_once_and_asks_for_words_after_the_dwell() {
        let db = BrowserDb::memory();
        let mut rec = Recorder::default();
        let id = crate::tabs::TabId(7);
        assert_eq!(rec.observe(&db, id, true, "https://a.example/", "", true, T0), Note::Nothing);
        assert_eq!(rec.observe(&db, id, true, "https://a.example/", "A", true, T0 + 1_000), Note::Nothing);
        assert_eq!(db.recent(5)[0].title, "A", "the late title lands");
        assert_eq!(db.recent(5)[0].count, 1, "polling is not a visit");
        assert_eq!(rec.observe(&db, id, true, "https://a.example/", "A", true, T0 + 9_999), Note::Nothing);
        assert_eq!(rec.observe(&db, id, true, "https://a.example/", "A", true, T0 + 10_000), Note::WantText);
        assert_eq!(rec.observe(&db, id, true, "https://a.example/", "A", true, T0 + 20_000), Note::Nothing, "asked once");
        // Hidden resets the dwell.
        rec.observe(&db, id, true, "https://b.example/", "B", false, T0 + 30_000);
        assert_eq!(rec.observe(&db, id, true, "https://b.example/", "B", true, T0 + 31_000), Note::Nothing);
        assert_eq!(rec.observe(&db, id, true, "https://b.example/", "B", true, T0 + 40_000), Note::Nothing);
        assert_eq!(rec.observe(&db, id, true, "https://b.example/", "B", true, T0 + 41_000), Note::WantText);
        // A session's tab never reaches history.
        rec.observe(&db, crate::tabs::TabId(8), false, "https://agent.example/", "Agent", true, T0);
        assert!(db.search("agent", 5).is_empty());
        assert_eq!(db.len(), 2);
    }

    /// A-062: the title a page carries over from the blank document it
    /// replaced ("about:blank" while example.org's first load is under
    /// way, or for a download's URL, which never commits a document) is no
    /// title: the visit keeps none, and the page's own title lands later.
    #[test]
    fn a_blank_documents_title_never_names_a_visit() {
        let db = BrowserDb::memory();
        let mut rec = Recorder::default();
        let id = crate::tabs::TabId(9);
        rec.observe(&db, id, true, "https://example.org/", "about:blank", true, T0);
        assert_eq!(db.recent(5)[0].title, "", "no title yet, not about:blank");
        rec.observe(&db, id, true, "https://example.org/", "Example Domain", true, T0 + 500);
        assert_eq!(db.recent(5)[0].title, "Example Domain", "the page's own title lands");
        rec.observe(&db, id, true, "https://example.org/", "about:blank", true, T0 + 900);
        assert_eq!(db.recent(5)[0].title, "Example Domain", "and a blank one never replaces it");
    }

    #[test]
    fn ago_reads_like_the_board() {
        assert_eq!(baaz_core::clock::relative_time(T0, T0 + 5_000, baaz_core::clock::AgeStyle::History), "just now");
        assert_eq!(baaz_core::clock::relative_time(T0, T0 + 5 * 60_000, baaz_core::clock::AgeStyle::History), "5 min ago");
        assert_eq!(baaz_core::clock::relative_time(T0, T0 + DAY_MS + 1, baaz_core::clock::AgeStyle::History), "yesterday");
        assert_eq!(baaz_core::clock::relative_time(T0, T0 + 2 * DAY_MS + 1, baaz_core::clock::AgeStyle::History), "2 days ago");
        assert_eq!(baaz_core::clock::relative_time(T0, T0 + 8 * DAY_MS, baaz_core::clock::AgeStyle::History), "last week");
    }

    #[test]
    fn host_of_strips_scheme_www_port_and_userinfo() {
        assert_eq!(host_of("https://www.Example.com:8443/a?b#c"), "example.com");
        assert_eq!(host_of("http://u:p@sub.example.com/"), "sub.example.com");
        assert_eq!(host_of("example.com"), "example.com");
    }
}
