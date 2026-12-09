//! The bridge's per-session token.
//!
//! `mcp-bridge` identifies its session by argv and reads the session token
//! from [`ENV`]. The socket service checks both before accepting a call.
//! A process that can read the relay's environment can obtain the token.
//!
//! Baaz keeps its token registry in memory. A relaunch mints new tokens, and
//! every agent child is relaunched with them. Delete revokes the token.
//! Archive suspends trust. A child shared across sessions retains its
//! token for reopen; a replacement child gets a fresh one.
//!
//! Beside it each session has an **open ticket** ([`open_ticket_for`]): a
//! second secret that the agent's own shell may hold (the token never
//! reaches it) and that authorizes one thing only — showing a page in the
//! session's Page, what the `open` shim ([`crate::open_shim`]) asks for.
//! It lives in its own map, so no session id can name a ticket as a token.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Mutex, OnceLock};

/// The environment variable the bridge reads its token from.
pub const ENV: &str = "BAAZ_BRIDGE_TOKEN";

fn tokens() -> &'static Mutex<HashMap<String, String>> {
    static TOKENS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    TOKENS.get_or_init(Default::default)
}

fn tickets() -> &'static Mutex<HashMap<String, String>> {
    static TICKETS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    TICKETS.get_or_init(Default::default)
}

/// 32 random hex characters (16 bytes from the OS).
fn mint() -> String {
    let mut bytes = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut bytes)).is_ok();
    if !filled {
        // No /dev/urandom: fall back to the std hasher's per-process random
        // keys, mixed with the time. Never a constant.
        use std::hash::{BuildHasher, Hasher};
        let state = std::collections::hash_map::RandomState::new();
        for chunk in bytes.chunks_mut(8) {
            let mut hasher = state.build_hasher();
            hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
            chunk.copy_from_slice(&hasher.finish().to_le_bytes()[..chunk.len()]);
        }
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The token for `session`: minted on first ask, the same for the life of
/// this process until [`forget`] drops it.
pub fn token_for(session: &str) -> String {
    let mut map = tokens().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    map.entry(session.to_owned()).or_insert_with(mint).clone()
}

/// `session`'s open ticket: minted on first ask like [`token_for`], never
/// equal to it, and good only for [`verify_open`].
pub fn open_ticket_for(session: &str) -> String {
    let mut map = tickets().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    map.entry(session.to_owned()).or_insert_with(mint).clone()
}

/// Forget `session`'s token and open ticket: a call carrying either is
/// refused from now on, and the next [`token_for`] mints a fresh one (the
/// session's next child, when it is opened again).
pub fn forget(session: &str) {
    tokens().lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(session);
    tickets().lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(session);
}

/// Whether `token` is `session`'s. A session never minted here has no token,
/// so nothing verifies for it. The comparison takes the same time wherever
/// the strings differ.
pub fn verify(session: &str, token: Option<&str>) -> bool {
    matches_in(tokens(), session, token)
}

/// Whether `ticket` is `session`'s open ticket ([`open_ticket_for`]). The
/// session's bridge token is not one.
pub fn verify_open(session: &str, ticket: Option<&str>) -> bool {
    matches_in(tickets(), session, ticket)
}

fn matches_in(map: &Mutex<HashMap<String, String>>, session: &str, token: Option<&str>) -> bool {
    let Some(token) = token else { return false };
    let map = map.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(expected) = map.get(session) else { return false };
    let (a, b) = (expected.as_bytes(), token.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_stable_per_session_and_distinct_between_sessions() {
        let a = token_for("tok-a");
        assert_eq!(a, token_for("tok-a"));
        assert_eq!(a.len(), 32);
        assert_ne!(a, token_for("tok-b"));
    }

    #[test]
    fn only_the_sessions_own_token_verifies() {
        let a = token_for("tok-c");
        let b = token_for("tok-d");
        assert!(verify("tok-c", Some(&a)));
        assert!(!verify("tok-c", Some(&b)), "another session's token");
        assert!(!verify("tok-c", None), "missing");
        assert!(!verify("tok-c", Some("")), "empty");
        assert!(!verify("never-minted", Some(&a)), "unknown session");
    }

    #[test]
    fn an_open_ticket_opens_only_and_a_token_is_no_ticket() {
        let token = token_for("tok-f");
        let ticket = open_ticket_for("tok-f");
        assert_ne!(ticket, token);
        assert_eq!(ticket, open_ticket_for("tok-f"));
        assert!(verify_open("tok-f", Some(&ticket)));
        assert!(!verify_open("tok-f", Some(&token)), "the bridge token is not a ticket");
        assert!(!verify("tok-f", Some(&ticket)), "a ticket is not the bridge token");
        assert!(!verify_open("tok-g", Some(&ticket)), "another session's");
        forget("tok-f");
        assert!(!verify_open("tok-f", Some(&ticket)), "forgotten with the token");
    }

    #[test]
    fn a_forgotten_sessions_token_is_refused_and_a_new_one_is_minted() {
        let old = token_for("tok-e");
        forget("tok-e");
        assert!(!verify("tok-e", Some(&old)), "refused once forgotten");
        let fresh = token_for("tok-e");
        assert_ne!(fresh, old);
        assert!(verify("tok-e", Some(&fresh)));
        assert!(!verify("tok-e", Some(&old)));
    }
}
