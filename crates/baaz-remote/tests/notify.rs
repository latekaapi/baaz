//! The notification a phone gets: its payload (what the service worker
//! reads, spec §2.6), the relay's `push` frame, and "hide details".

use baaz_remote::notify::{notification, push_frame, Event, Notification};
use baaz_remote::wire::{Answer, Ask, AskKind, AskOption};

fn approval(detail: &str) -> Ask {
    Ask {
        id: "a1".into(),
        kind: AskKind::Approval,
        headline: "Run a command".into(),
        detail: detail.into(),
        options: vec![
            AskOption { answer: Answer::Once, choice: "c-once".into() },
            AskOption { answer: Answer::AlwaysHere, choice: "c-always".into() },
            AskOption { answer: Answer::Deny, choice: "c-deny".into() },
        ],
        ..Ask::default()
    }
}

#[test]
fn an_approval_carries_its_once_and_deny_choices() {
    let n = notification("mac", "pair", "s1", "Fix the build", Event::NeedsYou(Some(&approval("cargo test"))), false);
    let v: serde_json::Value = serde_json::to_value(&n).unwrap();
    assert_eq!(v["mac_id"], "mac");
    assert_eq!(v["pair_id"], "pair");
    assert_eq!(v["sid"], "s1");
    assert_eq!(v["tag"], "s1");
    assert_eq!(v["title"], "Fix the build");
    assert_eq!(v["body"], "Waiting for your approval");
    assert_eq!(v["ask"]["approve_choice"], "c-once", "never a wider answer");
    assert_eq!(v["ask"]["deny_choice"], "c-deny");
    assert_eq!(v["ask"]["detail"], "cargo test");
    assert_eq!(v["ask"]["kind"], "approval");
}

#[test]
fn hidden_details_carry_no_title_command_or_ask() {
    let n = notification("mac", "pair", "s1", "Secret project name", Event::NeedsYou(Some(&approval("rm -rf secret"))), true);
    let text = serde_json::to_string(&n).unwrap();
    assert!(!text.contains("Secret project") && !text.contains("rm -rf"), "{text}");
    assert_eq!(n.title, "Baaz");
    assert_eq!(n.body, "A session needs you");
    assert!(n.ask.is_none());
}

#[test]
fn finished_failed_and_questions_offer_no_actions() {
    for (event, body) in [(Event::Finished, "Finished"), (Event::Failed, "Stopped with an error"), (Event::NeedsYou(None), "Has a question for you")] {
        let n: Notification = notification("m", "p", "s", "T", event, false);
        assert_eq!(n.body, body);
        assert!(n.ask.is_none());
    }
}

#[test]
fn the_push_frame_holds_only_ciphertext_and_a_hashed_topic() {
    let frame = push_frame("pair", "https://fcm.googleapis.com/fcm/send/x", "s1", &[1, 2, 3]);
    let v: serde_json::Value = serde_json::from_str(&frame).unwrap();
    assert_eq!(v["t"], "push");
    assert_eq!(v["pair_id"], "pair");
    assert_eq!(v["id"], "pair", "the relay's push_result names the phone whose subscription it was");
    assert_eq!(v["urgency"], "high");
    assert_eq!(v["body"], "AQID");
    let topic = v["topic"].as_str().unwrap();
    assert!(topic.len() <= 32 && topic != "s1" && topic.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    assert!(v["ttl"].as_u64().unwrap() <= 600);
}
