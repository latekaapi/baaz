//! What the Mac says to the relay itself (remote/protocol/relay.md): the
//! challenge answer, the signed allow-list, slots, and reading what the
//! relay says back. remote/protocol/vectors/relay.json carries the frames
//! so the relay's tests check them with its own code.

use baaz_remote::pairing::Identity;
use baaz_remote::relay::{allow_frame, allow_message, auth_frame, cmd_http_reply_frame, open_slot_frame, parse, token_hash, AllowEntry, RelayMsg};

fn entries() -> Vec<AllowEntry> {
    vec![
        AllowEntry { pair_id: "pair-b".into(), token_hash: token_hash("token-b") },
        AllowEntry { pair_id: "pair-a".into(), token_hash: token_hash("token-a") },
    ]
}

#[test]
fn token_hash_is_hex_sha256_of_the_text() {
    assert_eq!(token_hash("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

#[test]
fn allow_message_sorts_entries() {
    assert_eq!(
        allow_message("macid", 3, &entries()),
        format!("baaz-allow/1\nmacid\n3\npair-a {}\npair-b {}\n", token_hash("token-a"), token_hash("token-b"))
    );
}

#[test]
fn parses_what_the_relay_says() {
    assert_eq!(parse(r#"{"t":"challenge","c":"AAAA"}"#), RelayMsg::Challenge { c: "AAAA".into() });
    assert_eq!(parse(r#"{"t":"authed"}"#), RelayMsg::Authed);
    assert_eq!(parse(r#"{"t":"pong"}"#), RelayMsg::Pong);
    assert_eq!(parse(r#"{"t":"pair","slot":"s","m":"{}"}"#), RelayMsg::Pair { slot: "s".into(), m: "{}".into() });
    assert_eq!(parse(r#"{"t":"pair_closed","slot":"s"}"#), RelayMsg::PairClosed { slot: "s".into() });
    assert_eq!(parse(r#"{"t":"relay_error","code":"stale_allow"}"#), RelayMsg::RelayError { code: "stale_allow".into() });
    assert_eq!(
        parse(r#"{"t":"push_result","id":"n","status":410}"#),
        RelayMsg::PushResult { id: Some("n".into()), status: 410, error: None }
    );
    assert_eq!(parse(r#"{"s":"a.b.c"}"#), RelayMsg::Sealed(r#"{"s":"a.b.c"}"#.into()));
    assert_eq!(
        parse(r#"{"t":"cmd_http","req":"r1","pair_id":"a","frame":"{}"}"#),
        RelayMsg::CmdHttp { req: "r1".into(), pair_id: "a".into(), frame: "{}".into() }
    );
    assert_eq!(cmd_http_reply_frame("r1", "{}"), r#"{"t":"cmd_http_reply","req":"r1","frame":"{}"}"#);
    assert_eq!(parse(r#"{"t":"from_the_future"}"#), RelayMsg::Unknown);
    assert_eq!(parse("not json"), RelayMsg::Unknown);
}

#[test]
fn relay_vectors_hold() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../remote/protocol/vectors/relay.json");
    let identity = Identity::from_seed([5; 32]);
    let challenge = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA";
    let auth = auth_frame(&identity, challenge).expect("a base64url challenge");
    assert!(auth_frame(&identity, "not base64!").is_none());
    let allow = allow_frame(&identity, 7, &entries());
    let slot = open_slot_frame("slot-1", "slot-token", 1_765_800_300_000);
    let vectors = serde_json::json!({
        "mac_id": identity.mac_id(), "challenge": challenge, "auth": auth,
        "allow_version": 7, "allow_message": allow_message(&identity.mac_id(), 7, &entries()), "allow": allow,
        "open_slot": slot,
    });
    if std::env::var("BAAZ_REMOTE_WRITE_VECTORS").as_deref() == Ok("1") {
        std::fs::write(&path, serde_json::to_string_pretty(&vectors).unwrap() + "\n").unwrap();
    }
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing vectors: {}", path.display()));
    // Ed25519 is deterministic: the frames are byte-stable.
    assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap(), vectors);
}
