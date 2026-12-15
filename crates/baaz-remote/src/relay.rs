//! What a Mac says to the relay itself (`remote/protocol/relay.md`): the
//! answer to the relay's challenge, the signed allow-list, pairing slots,
//! and reading the relay's replies. Everything for a phone travels sealed
//! (see [`crate::seal`]) and is opaque here. Pure frames in and out: the
//! transport is the caller's.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::pairing::Identity;

/// The label the Mac signs the relay's challenge under.
pub const AUTH_LABEL: &str = "baaz-relay/1";
/// The label opening the allow-list's signed text.
pub const ALLOW_LABEL: &str = "baaz-allow/1";

/// Hex SHA-256 of a token's text: what the relay keeps instead of tokens.
pub fn token_hash(token: &str) -> String {
    digest(&SHA256, token.as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// The upgrade header that carries the owner's enrollment secret. A Mac id
/// nobody has claimed yet is refused (403) without it.
pub const ENROLL_HEADER: &str = "X-Baaz-Enroll";

/// The bearer text a paired phone presents: its 32-byte relay token in
/// base64url. The allow-list holds [`token_hash`] of this text.
pub fn bearer(relay_token: &[u8]) -> String {
    B64.encode(relay_token)
}

/// The answer to `{"t":"challenge","c":…}`. `None` when the challenge is
/// not base64url.
pub fn auth_frame(identity: &Identity, challenge: &str) -> Option<String> {
    let challenge = B64.decode(challenge).ok()?;
    let mut signed = format!("{AUTH_LABEL}{}", identity.mac_id()).into_bytes();
    signed.extend_from_slice(&challenge);
    let frame = json!({
        "t": "auth",
        "mac_pub": B64.encode(identity.public()),
        "sig": B64.encode(identity.sign(&signed)),
    });
    Some(frame.to_string())
}

/// One phone the relay lets in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowEntry {
    /// The pairing.
    pub pair_id: String,
    /// [`token_hash`] of its relay token.
    pub token_hash: String,
}

/// The text the Mac signs for an allow-list: label, Mac id, version, then
/// one `"<pair_id> <token_hash>"` line per entry sorted by pair id.
pub fn allow_message(mac_id: &str, version: u64, entries: &[AllowEntry]) -> String {
    let mut sorted: Vec<&AllowEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.pair_id.cmp(&b.pair_id));
    let mut text = format!("{ALLOW_LABEL}\n{mac_id}\n{version}\n");
    for entry in sorted {
        text.push_str(&format!("{} {}\n", entry.pair_id, entry.token_hash));
    }
    text
}

/// `set_allow`: replaces the relay's list with `entries` at `version`,
/// which must be higher than the relay's current one.
pub fn allow_frame(identity: &Identity, version: u64, entries: &[AllowEntry]) -> String {
    let sig = identity.sign(allow_message(&identity.mac_id(), version, entries).as_bytes());
    json!({ "t": "set_allow", "version": version, "entries": entries, "sig": B64.encode(sig) }).to_string()
}

/// `open_slot`: the one pairing slot, usable once before `exp` (unix ms).
pub fn open_slot_frame(slot_id: &str, token: &str, exp: u64) -> String {
    json!({ "t": "open_slot", "slot_id": slot_id, "token_hash": token_hash(token), "exp": exp }).to_string()
}

/// `close_slot`.
pub fn close_slot_frame() -> String {
    json!({ "t": "close_slot" }).to_string()
}

/// `pair`: a pairing message for the phone on slot `slot`.
pub fn pair_frame(slot: &str, message: &str) -> String {
    json!({ "t": "pair", "slot": slot, "m": message }).to_string()
}

/// `ping`: answered `pong` once the relay has applied every earlier frame.
/// The Mac's sealed reply to a [`RelayMsg::CmdHttp`].
pub fn cmd_http_reply_frame(req: &str, frame: &str) -> String {
    json!({ "t": "cmd_http_reply", "req": req, "frame": frame }).to_string()
}

pub fn ping_frame() -> String {
    json!({ "t": "ping" }).to_string()
}

/// What the relay says to the Mac.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayMsg {
    /// Sign this to authenticate.
    Challenge {
        /// The challenge, base64url.
        c: String,
    },
    /// Authenticated.
    Authed,
    /// The answer to [`ping_frame`].
    Pong,
    /// A pairing message from the phone on `slot`.
    Pair {
        /// The slot.
        slot: String,
        /// The phone's message.
        m: String,
    },
    /// The pairing phone went away.
    PairClosed {
        /// The slot.
        slot: String,
    },
    /// A refused control frame.
    RelayError {
        /// Why.
        code: String,
    },
    /// What the push service said.
    PushResult {
        /// The push's id, when it had one.
        id: Option<String>,
        /// The push service's HTTP status; 0 when the relay did not post.
        status: u16,
        /// Why it did not post.
        error: Option<String>,
    },
    /// A sealed frame a phone posted over HTTP (its notification action);
    /// answer with [`cmd_http_reply_frame`] within 10 s.
    CmdHttp {
        /// The request to answer.
        req: String,
        /// The pairing it came from.
        pair_id: String,
        /// The sealed frame.
        frame: String,
    },
    /// A sealed frame from a phone, verbatim.
    Sealed(String),
    /// Anything else (a newer relay).
    Unknown,
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Tagged {
    Challenge { c: String },
    Authed,
    Pong,
    Pair { slot: String, m: String },
    PairClosed { slot: String },
    CmdHttp { req: String, pair_id: String, frame: String },
    RelayError { code: String },
    PushResult {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        status: u16,
        #[serde(default)]
        error: Option<String>,
    },
}

/// Read one frame from the relay.
pub fn parse(text: &str) -> RelayMsg {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return RelayMsg::Unknown;
    };
    if value.get("s").is_some_and(|s| s.is_string()) {
        return RelayMsg::Sealed(text.to_owned());
    }
    match serde_json::from_value::<Tagged>(value) {
        Ok(Tagged::Challenge { c }) => RelayMsg::Challenge { c },
        Ok(Tagged::Authed) => RelayMsg::Authed,
        Ok(Tagged::Pong) => RelayMsg::Pong,
        Ok(Tagged::Pair { slot, m }) => RelayMsg::Pair { slot, m },
        Ok(Tagged::PairClosed { slot }) => RelayMsg::PairClosed { slot },
        Ok(Tagged::CmdHttp { req, pair_id, frame }) => RelayMsg::CmdHttp { req, pair_id, frame },
        Ok(Tagged::RelayError { code }) => RelayMsg::RelayError { code },
        Ok(Tagged::PushResult { id, status, error }) => RelayMsg::PushResult { id, status, error },
        Err(_) => RelayMsg::Unknown,
    }
}
