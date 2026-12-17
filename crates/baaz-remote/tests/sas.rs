//! The short authentication string (spec §2.3 step 4): 4 bytes → 4 emoji
//! from remote/protocol/sas-emoji.txt, a table both sides read. The table is
//! 256 distinct, single-code-point emoji with names. The pairing vectors
//! (remote/protocol/vectors/pairing.json) let the TypeScript side check it
//! derives the same keys, confirms and emoji from the same exchange.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use baaz_remote::pairing::{confirm_tag, derive_for_vectors, transcript, Identity, MacPairing, PairMsg, PhonePairing};
use baaz_remote::sas::{emoji, table};

#[test]
fn table_is_256_distinct_single_code_points() {
    let t = table();
    assert_eq!(t.len(), 256);
    let distinct: std::collections::HashSet<&str> = t.iter().map(|(e, _)| *e).collect();
    assert_eq!(distinct.len(), 256);
    for (e, name) in &t {
        assert_eq!(e.chars().count(), 1, "{e} is one code point (no ZWJ, skin tone or selector)");
        assert!(!name.is_empty(), "{e} has a name");
    }
}

#[test]
fn sas_bytes_pick_table_rows() {
    let t = table();
    assert_eq!(emoji([0, 1, 254, 255]), [t[0].0, t[1].0, t[254].0, t[255].0]);
}

fn b(v: &serde_json::Value, key: &str) -> Vec<u8> {
    B64.decode(v[key].as_str().unwrap_or_else(|| panic!("{key}"))).unwrap()
}

#[test]
fn pairing_vectors_hold() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../remote/protocol/vectors/pairing.json");
    if std::env::var("BAAZ_REMOTE_WRITE_VECTORS").as_deref() == Ok("1") {
        // One honest run, recorded with the values both sides derive.
        let identity = Identity::from_seed([3; 32]);
        let (mut mac, link) = MacPairing::open(&identity, "wss://relay.test", 1_765_800_000_000);
        let (mut phone, p1) = PhonePairing::start(&link, "Pixel", 1_765_800_000_000).unwrap();
        let PairMsg::P1 { commit, .. } = p1.clone() else { unreachable!() };
        let p2 = mac.receive(p1, 1_765_800_000_000).unwrap().unwrap();
        let PairMsg::P2 { e_pub: em, n: nm, sig } = p2.clone() else { unreachable!() };
        let p3 = phone.receive(p2).unwrap().unwrap();
        let PairMsg::P3 { e_pub: ep, n: np } = p3.clone() else { unreachable!() };
        mac.receive(p3, 1_765_800_000_000).unwrap();
        let sas = mac.sas().unwrap();
        let vectors = serde_json::json!({
            "link": link, "link_url": link.to_url("https://app.test"), "mac_pub": link.k, "mac_id": link.m, "slot": link.s,
            "commit": B64.encode(&commit), "em_pub": B64.encode(&em), "nm": B64.encode(&nm), "sig": B64.encode(&sig),
            "ep_pub": B64.encode(&ep), "np": B64.encode(&np),
            "ss": B64.encode(mac.shared_secret_for_vectors().unwrap()),
            "sas": sas, "emoji": emoji(sas),
        });
        std::fs::write(&path, serde_json::to_string_pretty(&vectors).unwrap() + "\n").unwrap();
    }
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing vectors: {}", path.display()));
    let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
    // Everything derived is recomputed from the recorded exchange.
    let (slot, commit, em, nm, ep, np, ss) = (b(&v, "slot"), b(&v, "commit"), b(&v, "em_pub"), b(&v, "nm"), b(&v, "ep_pub"), b(&v, "np"), b(&v, "ss"));
    let mut revealed = ep.clone();
    revealed.extend_from_slice(&np);
    assert_eq!(ring::digest::digest(&ring::digest::SHA256, &revealed).as_ref(), commit.as_slice(), "commit = SHA256(eP ‖ nP)");
    let mut signed = b"baaz-pair/1".to_vec();
    for part in [&slot, &commit, &em, &nm] {
        signed.extend_from_slice(part);
    }
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, b(&v, "mac_pub")).verify(&signed, &b(&v, "sig")).expect("the Mac's signature");
    let th = transcript(v["mac_id"].as_str().unwrap(), &slot, &commit, &em, &nm, &ep, &np);
    let (k_pair, k_conf, sas) = derive_for_vectors(&ss, &th);
    let derived = serde_json::json!({
        "th": B64.encode(&th), "k_pair": B64.encode(k_pair), "k_conf": B64.encode(&k_conf),
        "p4": B64.encode(confirm_tag(&k_conf, b"phone", &th)), "p5_confirm": B64.encode(confirm_tag(&k_conf, b"mac", &th)),
    });
    assert_eq!(serde_json::to_value(sas).unwrap(), v["sas"]);
    assert_eq!(serde_json::to_value(emoji(sas)).unwrap(), v["emoji"]);
    if std::env::var("BAAZ_REMOTE_WRITE_VECTORS").as_deref() == Ok("1") {
        v["derived"] = derived.clone();
        std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
    }
    assert_eq!(v["derived"], derived, "pairing.json's derived values are stale");
}
