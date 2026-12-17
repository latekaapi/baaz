//! Web Push message encryption (RFC 8291, aes128gcm, RFC 8188): the Mac
//! encrypts each notification to the phone's subscription so the relay and
//! the push service only carry ciphertext. Checked against the RFC's
//! Appendix A, byte for byte, and by a round trip through a real P-256
//! agreement.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use baaz_remote::push::{encrypt, encrypt_with, key_schedule, PushError, Subscription, MAX_PLAINTEXT};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::rand::SystemRandom;

fn b(text: &str) -> Vec<u8> {
    B64.decode(text.replace([' ', '\n'], "")).unwrap()
}

// RFC 8291 Appendix A.
const PLAINTEXT: &str = "V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24";
const AS_PUBLIC: &str = "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
const UA_PUBLIC: &str = "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
const SALT: &str = "DGv6ra1nlYgDCS1FRnbzlw";
const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";
const ECDH_SECRET: &str = "kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs";
const CEK: &str = "oIhVW04MRdy2XN9CiKLxTg";
const NONCE: &str = "4h_95klXJ5E_qnoN";
const HEADER: &str = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
const CIPHERTEXT: &str = "8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEsbI_0LpXMuGvnzQ";

#[test]
fn rfc8291_appendix_a_key_schedule() {
    let (cek, nonce) = key_schedule(&b(ECDH_SECRET), &b(UA_PUBLIC), &b(AS_PUBLIC), &b(AUTH), &b(SALT));
    assert_eq!(B64.encode(cek), CEK);
    assert_eq!(B64.encode(nonce), NONCE);
}

#[test]
fn rfc8291_appendix_a_message() {
    let salt: [u8; 16] = b(SALT).try_into().unwrap();
    let body = encrypt_with(&b(ECDH_SECRET), &b(AS_PUBLIC), &b(UA_PUBLIC), &b(AUTH), salt, &b(PLAINTEXT)).unwrap();
    let mut expected = b(HEADER);
    expected.extend(b(CIPHERTEXT));
    assert_eq!(B64.encode(&body), B64.encode(&expected));
}

/// The receiving side, as a browser does it: read the header, agree with
/// the sender's key, run the same schedule, open the one record.
fn decrypt(ua_private: EphemeralPrivateKey, ua_public: &[u8], auth: &[u8], body: &[u8]) -> Vec<u8> {
    let salt = &body[..16];
    assert_eq!(u32::from_be_bytes(body[16..20].try_into().unwrap()), 4096, "record size");
    let idlen = body[20] as usize;
    assert_eq!(idlen, 65, "the key id is the sender's uncompressed P-256 key");
    let as_public = &body[21..21 + idlen];
    let ecdh = agree_ephemeral(ua_private, &UnparsedPublicKey::new(&ECDH_P256, as_public), |s| s.to_vec()).unwrap();
    let (cek, nonce) = key_schedule(&ecdh, ua_public, as_public, auth, salt);
    let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek).unwrap());
    let mut record = body[21 + idlen..].to_vec();
    let plain = key.open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut record).unwrap();
    assert_eq!(plain.last(), Some(&2), "the last record ends with the 0x02 delimiter");
    plain[..plain.len() - 1].to_vec()
}

#[test]
fn round_trip_through_a_fresh_agreement() {
    let rng = SystemRandom::new();
    let ua_private = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
    let ua_public = ua_private.compute_public_key().unwrap().as_ref().to_vec();
    let auth = [9u8; 16];
    let sub = Subscription { p256dh: ua_public.clone(), auth: auth.to_vec() };
    let message = br#"{"sid":"s-1","title":"Waiting for your approval"}"#;
    let body = encrypt(&sub, message).unwrap();
    assert_ne!(body[..16], [0; 16], "a random salt");
    assert_eq!(decrypt(ua_private, &ua_public, &auth, &body), message);
    let again = encrypt(&sub, message).unwrap();
    assert_ne!(body, again, "each message has its own key and salt");
}

#[test]
fn refuses_bad_subscriptions_and_oversized_messages() {
    let rng = SystemRandom::new();
    let ua = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
    let ua_public = ua.compute_public_key().unwrap().as_ref().to_vec();
    let short_auth = Subscription { p256dh: ua_public.clone(), auth: vec![1; 8] };
    assert_eq!(encrypt(&short_auth, b"x"), Err(PushError::BadSubscription));
    let not_a_point = Subscription { p256dh: vec![4; 65], auth: vec![1; 16] };
    assert_eq!(encrypt(&not_a_point, b"x"), Err(PushError::BadSubscription));
    let sub = Subscription { p256dh: ua_public, auth: vec![1; 16] };
    assert_eq!(encrypt(&sub, &vec![b'a'; MAX_PLAINTEXT + 1]), Err(PushError::TooLarge));
    assert!(encrypt(&sub, &vec![b'a'; MAX_PLAINTEXT]).is_ok());
}

// The RFC's user agent private key: published test material, used only by
// the relay's mock push service to decrypt what this crate encrypted.
const UA_PRIVATE: &str = "q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94";

#[test]
fn push_vectors_hold() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../remote/protocol/vectors/push.json");
    let plaintext = r#"{"mac_id":"wyxim75c6m5p4ywv22ywilqweh","sid":"s-1","title":"Waiting for your approval","tag":"s-1"}"#;
    if std::env::var("BAAZ_REMOTE_WRITE_VECTORS").as_deref() == Ok("1") {
        // A real encryption by this crate, to the RFC's user agent key.
        let sub = Subscription { p256dh: b(UA_PUBLIC), auth: b(AUTH) };
        let body = encrypt(&sub, plaintext.as_bytes()).unwrap();
        let vectors = serde_json::json!({
            "ua_public": UA_PUBLIC, "ua_private": UA_PRIVATE, "auth": AUTH,
            "plaintext": plaintext, "body": B64.encode(&body),
        });
        std::fs::write(&path, serde_json::to_string_pretty(&vectors).unwrap() + "\n").unwrap();
    }
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing vectors: {}", path.display()));
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!((v["ua_public"].as_str(), v["auth"].as_str(), v["plaintext"].as_str()), (Some(UA_PUBLIC), Some(AUTH), Some(plaintext)));
    let body = b(v["body"].as_str().unwrap());
    assert_eq!(body.len(), baaz_remote::push::HEADER_LEN + plaintext.len() + 1 + 16);
    assert_eq!(&body[16..21], &[0, 0, 16, 0, 65], "record size 4096, a 65-byte key id");
}
