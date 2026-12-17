//! What a phone's notification says (spec §2.6): the payload its service
//! worker reads, encrypted to the phone by [`crate::push`], and the
//! relay's `push` frame that carries it. The relay and the push service
//! see only the ciphertext, the endpoint and a hashed topic.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ring::digest::{digest, SHA256};
use serde::Serialize;
use serde_json::json;

use crate::wire::{Answer, Ask, AskKind};

/// How long a push service keeps an undelivered notification, seconds.
pub const TTL: u64 = 600;

/// What happened to the session.
#[derive(Clone, Copy, Debug)]
pub enum Event<'a> {
    /// It waits on the person; the ask when there is one to show.
    NeedsYou(Option<&'a Ask>),
    Finished,
    Failed,
}

/// The payload (`sw-push.ts` `PushPayload`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Notification {
    pub mac_id: String,
    pub pair_id: String,
    pub sid: String,
    /// One notification per session: a newer one replaces it.
    pub tag: String,
    pub title: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask: Option<PushAsk>,
}

/// An approval the notification can answer: Approve sends `approve_choice`
/// (always the Once answer), Deny `deny_choice`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PushAsk {
    pub id: String,
    pub kind: &'static str,
    pub approve_choice: String,
    pub deny_choice: String,
    /// The command; the phone offers the actions only when all of it shows.
    pub detail: String,
}

/// The notification for `event` on session `sid`. With `hide_details`
/// it names neither the session nor the command, and offers no actions.
pub fn notification(mac_id: &str, pair_id: &str, sid: &str, title: &str, event: Event<'_>, hide_details: bool) -> Notification {
    let (body, ask) = match event {
        Event::NeedsYou(Some(ask)) if ask.kind == AskKind::Approval => ("Waiting for your approval".to_owned(), push_ask(ask)),
        Event::NeedsYou(Some(ask)) if ask.kind == AskKind::Question && !ask.detail.trim().is_empty() => {
            (format!("Asks: {}", ask.detail.lines().next().unwrap_or_default().trim()), None)
        }
        Event::NeedsYou(_) => ("Has a question for you".to_owned(), None),
        Event::Finished => ("Finished".to_owned(), None),
        Event::Failed => ("Stopped with an error".to_owned(), None),
    };
    let (title, body, ask) =
        if hide_details { ("Baaz".to_owned(), "A session needs you".to_owned(), None) } else { (title.to_owned(), body, ask) };
    Notification { mac_id: mac_id.into(), pair_id: pair_id.into(), sid: sid.into(), tag: sid.into(), title, body, ask }
}

fn push_ask(ask: &Ask) -> Option<PushAsk> {
    let choice = |answer: Answer| ask.options.iter().find(|o| o.answer == answer).map(|o| o.choice.clone());
    Some(PushAsk {
        id: ask.id.clone(),
        kind: "approval",
        approve_choice: choice(Answer::Once)?,
        deny_choice: choice(Answer::Deny)?,
        detail: ask.detail.clone(),
    })
}

/// `push`: the encrypted `body` for the phone's `endpoint`. The topic
/// (one pending notification per session at the push service) is a hash
/// of the session id, never the id. Its `id` is the phone's `pair_id`, so
/// the relay's `push_result` says whose subscription a 404/410 was.
pub fn push_frame(pair_id: &str, endpoint: &str, sid: &str, body: &[u8]) -> String {
    let topic: String = B64.encode(digest(&SHA256, sid.as_bytes()).as_ref()).chars().take(32).collect();
    json!({ "t": "push", "id": pair_id, "pair_id": pair_id, "endpoint": endpoint, "ttl": TTL, "urgency": "high", "topic": topic, "body": B64.encode(body) })
        .to_string()
}
