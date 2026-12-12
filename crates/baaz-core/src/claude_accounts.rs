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
        None => "Claude".to_owned(),
    }
}

/// Every added account, in the owner's order.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<Account>> {
    let mut stmt = conn.prepare("SELECT id, name, colour, created_at FROM claude_account ORDER BY position")?;
    let rows = stmt.query_map([], |row| Ok(Account { id: row.get(0)?, name: row.get(1)?, colour: row.get(2)?, created_at: row.get(3)? }))?;
    rows.collect()
}

/// Add an account at the end of the list. Its colour is the first of
/// [`COLOURS`] no other account wears (cycling once all are taken).
pub fn add(conn: &Connection, name: &str, now: i64) -> rusqlite::Result<Account> {
    crate::db::check_writer("add a Claude account");
    let taken = list(conn)?;
    let colour = COLOURS.iter().find(|c| !taken.iter().any(|a| a.colour == **c)).unwrap_or(&COLOURS[taken.len() % COLOURS.len()]);
    let account = Account { id: uuid::Uuid::new_v4().to_string(), name: clean_name(name), colour: (*colour).to_owned(), created_at: now };
    let position: i64 = conn.query_row("SELECT COALESCE(MAX(position), -1) + 1 FROM claude_account", [], |row| row.get(0))?;
    conn.execute(
        "INSERT INTO claude_account(id, position, name, colour, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![account.id, position, account.name, account.colour, account.created_at],
    )?;
    Ok(account)
}

fn clean_name(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() { "Claude".to_owned() } else { name.to_owned() }
}

/// Rename an account; an empty name is refused.
pub fn rename(conn: &Connection, id: &str, name: &str) -> rusqlite::Result<bool> {
    crate::db::check_writer("rename a Claude account");
    if name.trim().is_empty() {
        return Ok(false);
    }
    Ok(conn.execute("UPDATE claude_account SET name = ?2 WHERE id = ?1", params![id, name.trim()])? == 1)
}

/// Give an account another of [`COLOURS`]; any other word is refused.
pub fn set_colour(conn: &Connection, id: &str, colour: &str) -> rusqlite::Result<bool> {
    crate::db::check_writer("recolour a Claude account");
    if !COLOURS.contains(&colour) {
        return Ok(false);
    }
    Ok(conn.execute("UPDATE claude_account SET colour = ?2 WHERE id = ?1", params![id, colour])? == 1)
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
    crate::db::check_writer("remove a Claude account");
    if default_account(conn)?.as_deref() == Some(id) {
        conn.execute("DELETE FROM meta WHERE key = ?1", params![DEFAULT_KEY])?;
    }
    Ok(conn.execute("DELETE FROM claude_account WHERE id = ?1", params![id])? == 1)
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
    crate::db::check_writer("set the default Claude account");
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
    crate::db::check_writer("bind a session to a Claude account");
    Ok(conn.execute(
        "UPDATE session SET account_id = ?2 WHERE provider_key = 'claude-code' AND provider_session_id = ?1",
        params![provider_session_id, account],
    )? == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_comes_from_the_email_local_part() {
        assert_eq!(suggested_name("work@acme.com"), "Work");
        assert_eq!(suggested_name("ada.lovelace@example.com"), "Ada");
        assert_eq!(suggested_name("bob+claude@example.com"), "Bob");
        assert_eq!(suggested_name(""), "Claude");
        assert_eq!(suggested_name("@example.com"), "Claude");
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
            assert_eq!(sessions_on(&conn, &work.id).unwrap(), 1);
            set_default(&conn, Some(&work.id)).unwrap();
            assert_eq!(default_account(&conn).unwrap(), Some(work.id.clone()));
            assert!(remove(&conn, &work.id).unwrap());
            assert_eq!(session_account(&conn, "s-1").unwrap(), SessionAccount::Removed(work.id.clone()), "never silently moved");
            assert_eq!(default_account(&conn).unwrap(), None, "the default goes back to the default account");
        });
    }

    #[test]
    fn an_added_account_has_its_own_folder() {
        assert_eq!(folder(Path::new("/s"), "abc"), PathBuf::from("/s/claude-accounts/abc"));
    }
}
