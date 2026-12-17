//! Sealed frames (spec §2.4): what travels through the relay.
//!
//! A frame is `{"s":"<b64u hdr>.<b64u nonce>.<b64u ct>"}`. `hdr` is the clear
//! JSON header `{v:1, p:pair_id, d:"m2p"|"p2m", e:epoch, c:ctr}` and is the
//! AEAD's additional data, so the relay can route by it but not change it.
//! The body is AES-256-GCM under a per-direction key derived from the
//! pairing's `K_pair` (HKDF-SHA256, salt = pair id, info
//! `"baaz-remote/1 m2p"` / `"… p2m"`), with a random 12-byte nonce.
//!
//! The epoch (unix ms ‖ 16 random bits) travels as a decimal string: it is
//! wider than a JavaScript number holds exactly.
//!
//! Only `ring` primitives are composed here; nothing is hand-rolled.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::hkdf;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

/// Which way a frame goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dir {
    /// Mac to phone.
    M2p,
    /// Phone to Mac.
    P2m,
}

/// A frame's clear header: the AEAD's additional data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    /// Frame format version: 1.
    pub v: u32,
    /// The pairing the frame belongs to.
    pub p: String,
    /// Its direction.
    pub d: Dir,
    /// The sender's epoch, as a decimal string.
    pub e: String,
    /// The sender's counter within the epoch.
    pub c: u64,
}

impl Header {
    /// The epoch as a number, when it is one.
    pub fn epoch(&self) -> Option<u64> {
        self.e.parse().ok()
    }
}

/// Why a frame was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// Not a frame at all.
    Malformed,
    /// For another pairing.
    WrongPair,
    /// Sent the other way (reflected).
    WrongDir,
    /// The header, nonce or body was changed, or sealed under another key.
    Forged,
}

/// `len` bytes of HKDF-SHA256(`salt`, `ikm`, `info`).
pub(crate) fn hkdf(salt: &[u8], ikm: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    struct Len(usize);
    impl hkdf::KeyType for Len {
        fn len(&self) -> usize {
            self.0
        }
    }
    let mut out = vec![0; len];
    let info = [info];
    hkdf::Salt::new(hkdf::HKDF_SHA256, salt)
        .extract(ikm)
        .expand(&info, Len(len))
        .and_then(|okm| okm.fill(&mut out))
        .expect("HKDF output within 255 blocks");
    out
}

fn aead_key(bytes: &[u8]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, bytes).expect("a 32-byte key"))
}

/// One pairing's frame keys, both directions.
pub struct FrameKeys {
    pair_id: String,
    m2p: LessSafeKey,
    p2m: LessSafeKey,
    raw_for_vectors: ([u8; 32], [u8; 32]),
}

fn key32(salt: &[u8], ikm: &[u8], info: &[u8]) -> [u8; 32] {
    hkdf(salt, ikm, info, 32).try_into().expect("32 bytes")
}

impl FrameKeys {
    /// Derive both directions' keys from `K_pair`.
    pub fn derive(k_pair: &[u8; 32], pair_id: &str) -> Self {
        let m2p = key32(pair_id.as_bytes(), k_pair, b"baaz-remote/1 m2p");
        let p2m = key32(pair_id.as_bytes(), k_pair, b"baaz-remote/1 p2m");
        Self { pair_id: pair_id.to_owned(), m2p: aead_key(&m2p), p2m: aead_key(&p2m), raw_for_vectors: (m2p, p2m) }
    }

    /// The pairing these keys belong to.
    pub fn pair_id(&self) -> &str {
        &self.pair_id
    }

    /// The derived key bytes, (m2p, p2m): only the shared test vectors read
    /// them, to prove both sides derive the same keys.
    pub fn key_bytes(&self) -> ([u8; 32], [u8; 32]) {
        self.raw_for_vectors
    }

    fn key(&self, dir: Dir) -> &LessSafeKey {
        match dir {
            Dir::M2p => &self.m2p,
            Dir::P2m => &self.p2m,
        }
    }

    /// Seal `plaintext` as frame `ctr` of sender `epoch`, with a fresh
    /// random nonce.
    pub fn seal(&self, dir: Dir, epoch: u64, ctr: u64, plaintext: &[u8]) -> String {
        let mut nonce = [0; 12];
        SystemRandom::new().fill(&mut nonce).expect("the system's random source");
        self.seal_with_nonce(dir, epoch, ctr, plaintext, nonce)
    }

    /// [`Self::seal`] with a given nonce: for the shared test vectors only.
    /// A nonce must never repeat under one key.
    pub fn seal_with_nonce(&self, dir: Dir, epoch: u64, ctr: u64, plaintext: &[u8], nonce: [u8; 12]) -> String {
        let header = Header { v: 1, p: self.pair_id.clone(), d: dir, e: epoch.to_string(), c: ctr };
        let hdr = serde_json::to_vec(&header).expect("a header encodes");
        let mut body = plaintext.to_vec();
        self.key(dir)
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(&hdr), &mut body)
            .expect("sealing fits AES-GCM's limits");
        let s = format!("{}.{}.{}", B64.encode(&hdr), B64.encode(nonce), B64.encode(&body));
        serde_json::json!({ "s": s }).to_string()
    }

    /// Open a frame that should be going `expect`: its header and plaintext.
    pub fn open(&self, expect: Dir, frame: &str) -> Result<(Header, Vec<u8>), OpenError> {
        let value: serde_json::Value = serde_json::from_str(frame).map_err(|_| OpenError::Malformed)?;
        let s = value.get("s").and_then(|s| s.as_str()).ok_or(OpenError::Malformed)?;
        let mut parts = s.split('.');
        let (Some(hdr), Some(nonce), Some(body), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return Err(OpenError::Malformed);
        };
        let hdr = B64.decode(hdr).map_err(|_| OpenError::Malformed)?;
        let nonce: [u8; 12] = B64.decode(nonce).ok().and_then(|n| n.try_into().ok()).ok_or(OpenError::Malformed)?;
        let mut body = B64.decode(body).map_err(|_| OpenError::Malformed)?;
        // The header is read before it is authenticated only to pick the key
        // and refuse the wrong pairing or direction early; the AEAD then
        // checks every byte of it.
        let header: Header = serde_json::from_slice(&hdr).map_err(|_| OpenError::Forged)?;
        if header.p != self.pair_id {
            return Err(OpenError::WrongPair);
        }
        if header.d != expect {
            return Err(OpenError::WrongDir);
        }
        if header.v != 1 || header.epoch().is_none() {
            return Err(OpenError::Malformed);
        }
        let plain = self
            .key(expect)
            .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(&hdr), &mut body)
            .map_err(|_| OpenError::Forged)?;
        Ok((header, plain.to_vec()))
    }
}

/// The pairing a frame says it belongs to, read from its clear header before
/// any key is chosen (p5 tells the phone its new pair id this way). Not
/// authenticated: opening the frame under that pairing's keys is.
pub fn peek_pair(frame: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(frame).ok()?;
    let hdr = value.get("s")?.as_str()?.split('.').next()?;
    let header: Header = serde_json::from_slice(&B64.decode(hdr).ok()?).ok()?;
    Some(header.p)
}
