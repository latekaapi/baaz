use std::collections::HashMap;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine as _;
use baaz_remote::push::key_schedule;
use baaz_remote::wire::{Answer, Ask, AskKind, AskOption, PushSub};
use provider::facts::Attention;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::rand::SystemRandom;

use super::{decide, person_at_mac, sealed, Target};
use crate::sidebar::tests::entry;
use crate::sidebar::{NeedKind, SessionEntry, SessionState};

fn working(id: &str) -> HashMap<String, SessionState> {
    HashMap::from([(id.to_owned(), SessionState::Working)])
}

fn waiting(id: &str) -> SessionEntry {
    let mut row = entry(id);
    row.label = "Fix the build".into();
    row.attention = vec![Attention::ApprovalPending];
    row
}

fn sub() -> PushSub {
    PushSub { endpoint: "https://fcm.googleapis.com/fcm/send/x".into(), p256dh: String::new(), auth: String::new() }
}

fn phones() -> Vec<Target> {
    vec![
        Target { pair_id: "loud".into(), muted: false, sub: Some(sub()) },
        Target { pair_id: "quiet".into(), muted: true, sub: Some(sub()) },
        Target { pair_id: "unsubscribed".into(), muted: false, sub: None },
    ]
}

fn ask() -> Ask {
    Ask {
        id: "a1".into(),
        kind: AskKind::Approval,
        detail: "cargo test".into(),
        options: vec![AskOption { answer: Answer::Once, choice: "once".into() }, AskOption { answer: Answer::Deny, choice: "deny".into() }],
        ..Ask::default()
    }
}

#[test]
fn no_push_when_frontmost_active() {
    assert!(person_at_mac(true, Duration::from_secs(5)));
    assert!(!person_at_mac(true, Duration::from_secs(121)), "in front but nobody there");
    assert!(!person_at_mac(false, Duration::ZERO), "another app in front");
    let row = waiting("s");
    let at_mac = decide(&working("s"), [&row], true, false, "mac", &phones(), |_| Some(ask()));
    assert!(at_mac.out.is_empty());
    assert_eq!(at_mac.states.get("s"), Some(&SessionState::NeedsYou(NeedKind::Approval)), "the look still advances");
    // The same move, seen again once the person left, is not news.
    assert!(decide(&at_mac.states, [&row], false, false, "mac", &phones(), |_| Some(ask())).out.is_empty());
}

#[test]
fn muted_pair_skipped() {
    let row = waiting("s");
    let away = decide(&working("s"), [&row], false, false, "mac", &phones(), |_| Some(ask()));
    let to: Vec<&str> = away.out.iter().map(|o| o.pair_id.as_str()).collect();
    assert_eq!(to, ["loud"], "not the muted phone, not the one with no subscription");
    let n = &away.out[0].notification;
    assert_eq!((n.title.as_str(), n.sid.as_str()), ("Fix the build", "s"));
    assert_eq!(n.ask.as_ref().map(|a| a.approve_choice.as_str()), Some("once"));
}

#[test]
fn finished_and_failed_push_too() {
    let mut done = entry("d");
    done.unread = true;
    let mut failed = entry("f");
    failed.last_error = Some("boom".into());
    let before = HashMap::from([("d".to_owned(), SessionState::Working), ("f".to_owned(), SessionState::Working)]);
    let out = decide(&before, [&done, &failed], false, false, "mac", &phones(), |_| None).out;
    let bodies: Vec<&str> = out.iter().map(|o| o.notification.body.as_str()).collect();
    assert_eq!(bodies, ["Finished", "Stopped with an error"]);
}

/// The check: a phone's subscription key decrypts the title and body, and
/// the relay's frame carries neither.
#[test]
fn the_phone_decrypts_title_and_body() {
    let rng = SystemRandom::new();
    let ua_private = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
    let ua_public = ua_private.compute_public_key().unwrap().as_ref().to_vec();
    let auth = [5u8; 16];
    let phone = PushSub { endpoint: sub().endpoint, p256dh: B64.encode(&ua_public), auth: B64.encode(auth) };
    let row = waiting("s");
    let targets = [Target { pair_id: "loud".into(), muted: false, sub: Some(phone.clone()) }];
    let out = &decide(&working("s"), [&row], false, false, "mac", &targets, |_| Some(ask())).out[0];
    let frame = sealed(out, &phone).unwrap();
    assert!(!frame.contains("Fix the build") && !frame.contains("cargo test") && !frame.contains(&phone.p256dh));
    let v: serde_json::Value = serde_json::from_str(&frame).unwrap();
    let body = B64.decode(v["body"].as_str().unwrap()).unwrap();
    let as_public = &body[21..86];
    let ecdh = agree_ephemeral(ua_private, &UnparsedPublicKey::new(&ECDH_P256, as_public), |s| s.to_vec()).unwrap();
    let (cek, nonce) = key_schedule(&ecdh, &ua_public, as_public, &auth, &body[..16]);
    let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek).unwrap());
    let mut record = body[86..].to_vec();
    let plain = key.open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut record).unwrap();
    let payload: serde_json::Value = serde_json::from_slice(&plain[..plain.len() - 1]).unwrap();
    assert_eq!(payload["title"], "Fix the build");
    assert_eq!(payload["body"], "Waiting for your approval");
    assert_eq!(payload["ask"]["detail"], "cargo test");
}

#[test]
fn hidden_details_reach_the_phone_without_a_title() {
    let row = waiting("s");
    let out = decide(&working("s"), [&row], false, true, "mac", &phones(), |_| Some(ask())).out;
    assert_eq!(out[0].notification.title, "Baaz");
    assert!(out[0].notification.ask.is_none());
}
