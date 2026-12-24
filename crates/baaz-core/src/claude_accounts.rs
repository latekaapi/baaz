//! The owner's Claude accounts (docs/93): each added account is the same
//! `claude` binary run with its own config folder, so its own sign-in, its
//! own Keychain item and its own usage.
//!
//! The **default account** is not a row. It is today's `claude-home` and the
//! shared Keychain login, so an owner with one account sees nothing change and
//! no session written before schema 17 moves: `session.account_id` is `NULL`
//! for it. An added account is a row here (name, colour, order) and a folder,
//! `<state>/claude-accounts/<id>/`. Its email and plan are read from
//! `claude auth status` in that folder, never stored.
//!
//! Owned here, next to the ACP agents, not by `Harness` or `SessionView`
//! (rule 9). `session.account_id` is keyed by session: its readers are the
//! spawn (which folder a child runs in), resume, import, delete, hand-off and
//! the header and composer chip.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension as _};

/// The colours an account can wear, as token names: the UI maps each to a
/// palette colour (rule 16: no hex here).
pub const COLOURS: [&str; 6] = ["blue", "green", "amber", "purple", "pink", "teal"];

/// The `meta` key holding the account new sessions take when no project
/// pins one; absent means the default account.
const DEFAULT_KEY: &str = "claude_default_account";

/// One added account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    /// The owner's word for it: "Work".
    pub name: String,
    /// One of [`COLOURS`].
    pub colour: String,
    pub created_at: i64,
}

/// Where an added account's config folder lives under the state folder.
pub fn folder(state: &Path, id: &str) -> PathBuf {
    state.join("claude-accounts").join(id)
}

/// A name from a sign-in email: its local part, cut at the first `.`, `+`,
/// `_` or `-`, with a capital first letter (`work@acme.com` → "Work",
/// `ada.lovelace@x` → "Ada"). The owner can rename it.
pub fn suggested_name(email: &str) -> String {
    let local = email.split('@').next().unwrap_or("").trim();
    let word = local.split(['.', '+', '_', '-']).find(|w| !w.is_empty()).unwrap_or("");
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Account".to_owned(),
    }
}

/// The last [`list`] read, for drawing without a store read: the composer's
/// rows and chip, the session header. `None` until the first read.
static ACCOUNTS: std::sync::RwLock<Option<Vec<Account>>> = std::sync::RwLock::new(None);

/// Which account each Claude Code session is on, as the store last said
/// ([`session_account`], [`bind_session`]): `Some(None)` is the default
/// account. A holder keyed by session id (rule 10).
static SESSION_ACCOUNTS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Option<String>>>> =
    std::sync::LazyLock::new(Default::default);

/// Each added account's last usage reading (docs/93 4.5), from the last
/// running child on it: the default account's stays on the provider's own
/// status. In memory: after a relaunch an account reads "no usage read
/// yet" until a session on it runs.
static ACCOUNT_USAGE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, crate::provider_status::UsageSnapshot>>> =
    std::sync::LazyLock::new(Default::default);

/// Each added account's last sign-in status read ([`read_status`]).
static ACCOUNT_STATUS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, AccountStatus>>> =
    std::sync::LazyLock::new(Default::default);

/// Keep an added account's newest usage reading.
pub fn record_usage(account: &str, snapshot: crate::provider_status::UsageSnapshot) {
    ACCOUNT_USAGE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(account.to_owned(), snapshot);
}

/// An added account's last usage reading, if a session on it read one.
pub fn usage_for(account: &str) -> Option<crate::provider_status::UsageSnapshot> {
    ACCOUNT_USAGE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(account).cloned()
}

/// An added account's last status read, if one happened.
pub fn status_for(account: &str) -> Option<AccountStatus> {
    ACCOUNT_STATUS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(account).cloned()
}

/// The accounts as last read, if any read happened.
pub fn cached() -> Option<Vec<Account>> {
    ACCOUNTS.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// The account a session was last known to be on: `None` when unknown,
/// `Some(None)` for the default account.
pub fn cached_session(provider_session_id: &str) -> Option<Option<String>> {
    SESSION_ACCOUNTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(provider_session_id).cloned()
}

fn remember_session(provider_session_id: &str, account: Option<String>) {
    SESSION_ACCOUNTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(provider_session_id.to_owned(), account);
}

/// A fork runs on its source's account (docs/93): bind `fork` to the
/// account `source` is on. Nothing to do when the source is on the
/// default account. Returns whether a binding was written.
pub fn inherit(conn: &Connection, source: &str, fork: &str) -> rusqlite::Result<bool> {
    let id: Option<String> = conn
        .query_row(
            "SELECT account_id FROM session WHERE provider_key = 'claude-code' AND provider_session_id = ?1",
            params![source],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let Some(id) = id else { return Ok(false) };
    crate::db::sessions::ensure_session(conn, "claude-code", fork, crate::db::sessions::ORIGIN_BAAZ)?;
    bind_session(conn, fork, Some(&id))
}

/// A provisional session id became its minted one: its account follows.
pub fn rekey_session(old: &str, new: &str) {
    let mut held = SESSION_ACCOUNTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(account) = held.remove(old) {
        held.entry(new.to_owned()).or_insert(account);
    }
}

/// Forget a deleted session's account.
pub fn forget_session(provider_session_id: &str) {
    SESSION_ACCOUNTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(provider_session_id);
}

/// Every added account, in the owner's order (and the cache's new value).
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<Account>> {
    let mut stmt = conn.prepare("SELECT id, name, colour, created_at FROM claude_account ORDER BY position")?;
    let rows = stmt.query_map([], |row| Ok(Account { id: row.get(0)?, name: row.get(1)?, colour: row.get(2)?, created_at: row.get(3)? }))?;
    let accounts: Vec<Account> = rows.collect::<rusqlite::Result<_>>()?;
    *ACCOUNTS.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(accounts.clone());
    Ok(accounts)
}

/// Add an account at the end of the list. Its colour is the first of
/// [`COLOURS`] no other account wears (cycling once all are taken).
pub fn add(conn: &Connection, name: &str, now: i64) -> rusqlite::Result<Account> {
    crate::db::check_writer("add an account");
    let taken = list(conn)?;
    let colour = COLOURS.iter().find(|c| !taken.iter().any(|a| a.colour == **c)).unwrap_or(&COLOURS[taken.len() % COLOURS.len()]);
    let account = Account { id: uuid::Uuid::new_v4().to_string(), name: clean_name(name), colour: (*colour).to_owned(), created_at: now };
    let position: i64 = conn.query_row("SELECT COALESCE(MAX(position), -1) + 1 FROM claude_account", [], |row| row.get(0))?;
    conn.execute(
        "INSERT INTO claude_account(id, position, name, colour, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![account.id, position, account.name, account.colour, account.created_at],
    )?;
    list(conn)?;
    Ok(account)
}

fn clean_name(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() { "Account".to_owned() } else { name.to_owned() }
}

/// Rename an account; an empty name is refused.
pub fn rename(conn: &Connection, id: &str, name: &str) -> rusqlite::Result<bool> {
    crate::db::check_writer("rename an account");
    if name.trim().is_empty() {
        return Ok(false);
    }
    let done = conn.execute("UPDATE claude_account SET name = ?2 WHERE id = ?1", params![id, name.trim()])? == 1;
    list(conn)?;
    Ok(done)
}

/// Give an account another of [`COLOURS`]; any other word is refused.
pub fn set_colour(conn: &Connection, id: &str, colour: &str) -> rusqlite::Result<bool> {
    crate::db::check_writer("recolour an account");
    if !COLOURS.contains(&colour) {
        return Ok(false);
    }
    let done = conn.execute("UPDATE claude_account SET colour = ?2 WHERE id = ?1", params![id, colour])? == 1;
    list(conn)?;
    Ok(done)
}

/// Put an account in with a known id: the capture fixture's rows
/// (`accounts-fixture`), whose ids its scripted statuses key on.
pub fn insert_with_id(conn: &Connection, id: &str, name: &str, colour: &str, now: i64) -> rusqlite::Result<()> {
    crate::db::check_writer("add an account");
    let position: i64 = conn.query_row("SELECT COALESCE(MAX(position), -1) + 1 FROM claude_account", [], |row| row.get(0))?;
    conn.execute(
        "INSERT OR REPLACE INTO claude_account(id, position, name, colour, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, position, name, colour, now],
    )?;
    list(conn)?;
    Ok(())
}

/// How many sessions run on `id`: Remove asks first when any do.
pub fn sessions_on(conn: &Connection, id: &str) -> rusqlite::Result<i64> {
    conn.query_row("SELECT count(*) FROM session WHERE account_id = ?1", params![id], |row| row.get(0))
}

/// Remove an account's row (the caller signs it out and deletes its
/// folder). Its sessions keep their `account_id`: they stay readable, and
/// [`session_account`] reports them as on a removed account, so they are
/// not silently continued on another. The default, if it was this one,
/// goes back to the default account.
pub fn remove(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    crate::db::check_writer("remove an account");
    if default_account(conn)?.as_deref() == Some(id) {
        conn.execute("DELETE FROM meta WHERE key = ?1", params![DEFAULT_KEY])?;
    }
    let done = conn.execute("DELETE FROM claude_account WHERE id = ?1", params![id])? == 1;
    list(conn)?;
    Ok(done)
}

/// The account new sessions take when their project pins none: an added
/// account's id, or `None` for the default account.
pub fn default_account(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let id: Option<String> = crate::db::schema::meta(conn, DEFAULT_KEY)?;
    match id {
        Some(id) if exists(conn, &id)? => Ok(Some(id)),
        _ => Ok(None),
    }
}

/// Make `id` (`None`: the default account) what new sessions take.
pub fn set_default(conn: &Connection, id: Option<&str>) -> rusqlite::Result<()> {
    crate::db::check_writer("set the default account");
    match id {
        Some(id) => conn.execute("INSERT INTO meta(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![DEFAULT_KEY, id])?,
        None => conn.execute("DELETE FROM meta WHERE key = ?1", params![DEFAULT_KEY])?,
    };
    Ok(())
}

fn exists(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM claude_account WHERE id = ?1)", params![id], |row| row.get(0))
}

/// What a Claude Code session runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionAccount {
    /// The default account (no row, or `account_id` `NULL`).
    Default,
    /// An added account that still exists.
    Added(Account),
    /// An account since removed: the session can be read, not continued.
    Removed(String),
}

/// The account a Claude Code session (by its provider session id) runs on.
pub fn session_account(conn: &Connection, provider_session_id: &str) -> rusqlite::Result<SessionAccount> {
    let id: Option<String> = conn
        .query_row(
            "SELECT account_id FROM session WHERE provider_key = 'claude-code' AND provider_session_id = ?1",
            params![provider_session_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    remember_session(provider_session_id, id.clone());
    let Some(id) = id else { return Ok(SessionAccount::Default) };
    let account = conn
        .query_row("SELECT id, name, colour, created_at FROM claude_account WHERE id = ?1", params![id], |row| {
            Ok(Account { id: row.get(0)?, name: row.get(1)?, colour: row.get(2)?, created_at: row.get(3)? })
        })
        .optional()?;
    Ok(account.map_or(SessionAccount::Removed(id), SessionAccount::Added))
}

/// Bind a Claude Code session to `account` (`None`: the default account).
/// A session keeps its account for life; moving to another is a hand-off.
pub fn bind_session(conn: &Connection, provider_session_id: &str, account: Option<&str>) -> rusqlite::Result<bool> {
    crate::db::check_writer("bind a session to an account");
    remember_session(provider_session_id, account.map(str::to_owned));
    Ok(conn.execute(
        "UPDATE session SET account_id = ?2 WHERE provider_key = 'claude-code' AND provider_session_id = ?1",
        params![provider_session_id, account],
    )? == 1)
}

/// What `claude auth status --json` says in an added account's folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountStatus {
    pub signed_in: bool,
    pub email: Option<String>,
    /// The plan in the app's words ("Max", "Pro").
    pub plan: Option<String>,
}

/// Decode `claude auth status --json` (a signed-out CLI exits 1 with
/// `{"loggedIn": false}`: the JSON decides, as for the default account).
pub fn parse_status(stdout: &str) -> Option<AccountStatus> {
    crate::provider_status::claude_account_status(stdout)
}

/// The two variables that make `claude` use an added account's folder and
/// its own Keychain item (docs/93 4.2).
pub fn folder_env(folder: &Path) -> [(&'static str, String); 2] {
    let folder = folder.to_string_lossy().into_owned();
    [("CLAUDE_CONFIG_DIR", folder.clone()), ("CLAUDE_SECURESTORAGE_CONFIG_DIR", folder)]
}

/// The line the sign-in terminal gets typed (not run): today's sign-in
/// with the account's folder kept instead of stripped (docs/93 4.3).
pub fn sign_in_line(folder: &Path) -> String {
    let [(a, x), (b, y)] = folder_env(folder);
    format!("{a}={} {b}={} claude auth login", shell_quote(&x), shell_quote(&y))
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Run `claude <args>` in an added account's folder. Blocking: off the UI
/// thread. Never in a test or a capture (rule 4): those read
/// [`scripted_status`].
fn run_in(program: &Path, folder: &Path, args: &[&str]) -> Option<String> {
    if cfg!(test) || crate::runtime::providers_scripted() {
        return None;
    }
    let mut command = provider::child_env::child_command(program);
    command.args(args);
    for (key, value) in folder_env(folder) {
        command.env(key, value);
    }
    provider::runtime::probe::run(&command, std::time::Duration::from_secs(15)).ok().map(|output| output.stdout)
}

/// Read an added account's sign-in (`claude auth status --json` in its
/// folder). Blocking.
pub fn read_status(program: &Path, folder: &Path) -> AccountStatus {
    let status = if cfg!(test) || crate::runtime::providers_scripted() {
        scripted_status(folder)
    } else {
        run_in(program, folder, &["auth", "status", "--json"]).as_deref().and_then(parse_status).unwrap_or_default()
    };
    if let Some(id) = folder.file_name() {
        ACCOUNT_STATUS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(id.to_string_lossy().into_owned(), status.clone());
    }
    status
}

/// Sign an added account out in its folder (Remove does this first).
/// Blocking; best-effort.
pub fn sign_out(program: &Path, folder: &Path) {
    let _ = run_in(program, folder, &["auth", "logout"]);
}

/// The offline status a capture or test reads: an account whose folder
/// name ends in `-out` is signed out, any other is signed in with a
/// fixture email made from its name.
pub fn scripted_status(folder: &Path) -> AccountStatus {
    let id = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if id.ends_with("-out") {
        return AccountStatus::default();
    }
    AccountStatus { signed_in: true, email: Some(format!("{id}@example.com")), plan: Some("Max".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_comes_from_the_email_local_part() {
        assert_eq!(suggested_name("work@acme.com"), "Work");
        assert_eq!(suggested_name("ada.lovelace@example.com"), "Ada");
        assert_eq!(suggested_name("bob+claude@example.com"), "Bob");
        assert_eq!(suggested_name(""), "Account");
        assert_eq!(suggested_name("@example.com"), "Account");
    }

    #[test]
    fn accounts_keep_order_colour_and_name() {
        let conn = crate::db::open_memory();
        crate::db::as_writer(|| {
            let work = add(&conn, "Work", 1).unwrap();
            let home = add(&conn, "  Personal ", 2).unwrap();
            assert_eq!((work.colour.as_str(), home.colour.as_str(), home.name.as_str()), ("blue", "green", "Personal"));
            assert_eq!(list(&conn).unwrap().iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Work", "Personal"]);
            assert!(rename(&conn, &work.id, "Acme").unwrap());
            assert!(!rename(&conn, &work.id, "  ").unwrap(), "an empty name is refused");
            assert!(set_colour(&conn, &work.id, "teal").unwrap());
            assert!(!set_colour(&conn, &work.id, "#ff0000").unwrap(), "only token names");
            let third = add(&conn, "Third", 3).unwrap();
            assert_eq!(third.colour, "blue", "the first colour nobody wears");
            assert_eq!(list(&conn).unwrap()[0], Account { id: work.id.clone(), name: "Acme".into(), colour: "teal".into(), created_at: 1 });
        });
    }

    #[test]
    fn a_session_is_on_the_default_an_added_or_a_removed_account() {
        let conn = crate::db::open_memory();
        crate::db::as_writer(|| {
            crate::db::sessions::ensure_session(&conn, "claude-code", "s-1", crate::db::sessions::ORIGIN_BAAZ).unwrap();
            assert_eq!(session_account(&conn, "s-1").unwrap(), SessionAccount::Default, "NULL: the default account");
            assert_eq!(session_account(&conn, "unknown").unwrap(), SessionAccount::Default);
            let work = add(&conn, "Work", 1).unwrap();
            assert!(bind_session(&conn, "s-1", Some(&work.id)).unwrap());
            assert_eq!(session_account(&conn, "s-1").unwrap(), SessionAccount::Added(work.clone()));
            assert_eq!(cached_session("s-1"), Some(Some(work.id.clone())), "drawing reads it without the store");
            assert!(inherit(&conn, "s-1", "s-1-fork").unwrap(), "a fork of a Work session runs on Work");
            assert_eq!(session_account(&conn, "s-1-fork").unwrap(), SessionAccount::Added(work.clone()));
            // The list is the whole process's: another test's store may have
            // filled it since.
            let drawn = |_| list(&conn).is_ok() && cached().is_some_and(|all| all.iter().any(|a| a.id == work.id));
            assert!((0..100).any(drawn), "drawing reads the accounts without the store too");
            assert_eq!(sessions_on(&conn, &work.id).unwrap(), 2, "s-1 and its fork");
            set_default(&conn, Some(&work.id)).unwrap();
            assert_eq!(default_account(&conn).unwrap(), Some(work.id.clone()));
            assert!(remove(&conn, &work.id).unwrap());
            assert_eq!(session_account(&conn, "s-1").unwrap(), SessionAccount::Removed(work.id.clone()), "never silently moved");
            assert_eq!(default_account(&conn).unwrap(), None, "the default goes back to the default account");
        });
    }

    #[test]
    fn a_status_reads_signed_in_email_and_plan_or_signed_out() {
        let signed_in = r#"{"loggedIn":true,"authMethod":"claude.ai","email":"work@acme.com","subscriptionType":"max"}"#;
        let status = parse_status(signed_in).unwrap();
        assert!(status.signed_in);
        assert_eq!(status.email.as_deref(), Some("work@acme.com"));
        assert!(status.plan.is_some());
        assert_eq!(parse_status(r#"{"loggedIn":false}"#), Some(AccountStatus::default()));
        assert_eq!(parse_status("not json"), None);
    }

    #[test]
    fn the_sign_in_line_keeps_the_folder_and_its_keychain_item() {
        let line = sign_in_line(Path::new("/s/claude-accounts/a b"));
        assert_eq!(line, "CLAUDE_CONFIG_DIR='/s/claude-accounts/a b' CLAUDE_SECURESTORAGE_CONFIG_DIR='/s/claude-accounts/a b' claude auth login");
        assert!(sign_in_line(Path::new("/it's")).contains(r"'/it'\''s'"));
        assert!(read_status(Path::new("/no/claude"), Path::new("/s/claude-accounts/x")).signed_in, "a test never runs the CLI");
        assert!(!read_status(Path::new("/no/claude"), Path::new("/s/claude-accounts/x-out")).signed_in);
    }

    #[test]
    fn an_added_account_has_its_own_folder() {
        assert_eq!(folder(Path::new("/s"), "abc"), PathBuf::from("/s/claude-accounts/abc"));
    }
}
