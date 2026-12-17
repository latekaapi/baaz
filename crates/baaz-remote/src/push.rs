//! Web Push message encryption (RFC 8291 over RFC 8188 `aes128gcm`).
//!
//! The Mac encrypts each notification to the phone's push subscription
//! (`p256dh`, `auth`), so the relay and the push service carry only
//! ciphertext; the browser decrypts it. Every message gets its own P-256
//! key pair and random salt, and goes out as one record. Composed from
//! `ring`'s ECDH, HKDF and AES-128-GCM.

use crate::seal::hkdf;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::rand::{SecureRandom, SystemRandom};

/// The record size written in the header: one record holds the whole message.
pub const RECORD_SIZE: u32 = 4096;
/// Salt, record size, key id length and the 65-byte key id.
pub const HEADER_LEN: usize = 16 + 4 + 1 + 65;
/// The longest message: the whole body (header, delimiter, tag) stays within
/// the 4096 bytes every push service must accept (RFC 8030 §7.2).
pub const MAX_PLAINTEXT: usize = 4096 - HEADER_LEN - 1 - 16;

/// The phone's push subscription keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subscription {
    /// The browser's uncompressed P-256 public key (65 bytes).
    pub p256dh: Vec<u8>,
    /// The 16-byte authentication secret.
    pub auth: Vec<u8>,
}

/// Why a message was not encrypted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushError {
    /// The subscription's key is not a P-256 point, or its secret is not 16 bytes.
    BadSubscription,
    /// The message is longer than [`MAX_PLAINTEXT`].
    TooLarge,
}

/// The content key and nonce (RFC 8291 §3.3–3.4 and RFC 8188 §2.2–2.3).
pub fn key_schedule(ecdh_secret: &[u8], ua_public: &[u8], as_public: &[u8], auth: &[u8], salt: &[u8]) -> ([u8; 16], [u8; 12]) {
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public);
    let ikm = hkdf(auth, ecdh_secret, &key_info, 32);
    let cek = hkdf(salt, &ikm, b"Content-Encoding: aes128gcm\0", 16).try_into().expect("16 bytes");
    let nonce = hkdf(salt, &ikm, b"Content-Encoding: nonce\0", 12).try_into().expect("12 bytes");
    (cek, nonce)
}

/// The message body from an agreed secret: header ‖ one sealed record.
/// [`encrypt`] is the way in; this step is public so the RFC's vectors,
/// which fix the sender's key, can check it.
pub fn encrypt_with(ecdh_secret: &[u8], as_public: &[u8], ua_public: &[u8], auth: &[u8], salt: [u8; 16], plaintext: &[u8]) -> Result<Vec<u8>, PushError> {
    if plaintext.len() > MAX_PLAINTEXT {
        return Err(PushError::TooLarge);
    }
    let key_id_len = u8::try_from(as_public.len()).map_err(|_| PushError::BadSubscription)?;
    let (cek, nonce) = key_schedule(ecdh_secret, ua_public, as_public, auth, &salt);
    let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek).expect("a 16-byte key"));
    let mut record = plaintext.to_vec();
    // The last (only) record ends with the 0x02 delimiter and no padding.
    record.push(2);
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut record)
        .expect("a record fits AES-GCM's limits");
    let mut body = Vec::with_capacity(HEADER_LEN + record.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(key_id_len);
    body.extend_from_slice(as_public);
    body.extend_from_slice(&record);
    Ok(body)
}

/// Encrypt one message to a subscription, with a fresh key pair and salt.
pub fn encrypt(sub: &Subscription, plaintext: &[u8]) -> Result<Vec<u8>, PushError> {
    if sub.auth.len() != 16 || sub.p256dh.len() != 65 {
        return Err(PushError::BadSubscription);
    }
    if plaintext.len() > MAX_PLAINTEXT {
        return Err(PushError::TooLarge);
    }
    let rng = SystemRandom::new();
    let private = EphemeralPrivateKey::generate(&ECDH_P256, &rng).map_err(|_| PushError::BadSubscription)?;
    let as_public = private.compute_public_key().map_err(|_| PushError::BadSubscription)?.as_ref().to_vec();
    let mut salt = [0; 16];
    rng.fill(&mut salt).expect("the system's random source");
    let peer = UnparsedPublicKey::new(&ECDH_P256, &sub.p256dh);
    let ecdh = agree_ephemeral(private, &peer, |secret| secret.to_vec()).map_err(|_| PushError::BadSubscription)?;
    encrypt_with(&ecdh, &as_public, &sub.p256dh, &sub.auth, salt, plaintext)
}
