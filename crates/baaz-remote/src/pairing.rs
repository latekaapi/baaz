//! Pairing a phone with a Mac (spec §2.3): QR link, commit/reveal, a 4-emoji
//! short authentication string and two HMAC confirms.
//!
//! 1. The Mac opens a slot and shows `https://<pwa>/pair#v1.<b64u JSON
//!    {r, m, k, s, t, e}>` — relay, mac id, the Mac's identity key, slot,
//!    slot token, expiry. The fragment never reaches a server.
//! 2. Phone → `p1 {commit = SHA256(eP_pub ‖ nP), device_name}`.
//! 3. Mac → `p2 {eM_pub, nM, sig}`, `sig = Ed25519(mac, "baaz-pair/1" ‖ slot
//!    ‖ commit ‖ eM_pub ‖ nM)`; the phone checks it against `k` from the QR,
//!    so the relay cannot pose as the Mac.
//! 4. Phone → `p3 {eP_pub, nP}`; the Mac checks the commit, so a relay
//!    posing as the phone cannot grind `eP` toward the Mac's emoji (one try
//!    at 32 bits).
//! 5. Both derive `th`, `ss = X25519`, `K_pair`, `K_conf` and 4 SAS bytes
//!    (→ 4 emoji) and ask their person. The phone's "These match" sends
//!    `p4 {HMAC(K_conf, "phone" ‖ th)}`; the Mac keeps the pairing only when
//!    its own button was pressed **and** p4 verified, then sends `p5`, sealed
//!    under the new pairing's m2p key: `{confirm = HMAC(K_conf, "mac" ‖ th),
//!    pair_id, relay_token, mac_name}`. "They don't match", a bad confirm,
//!    expiry or anything out of order aborts both; nothing is kept.
//!
//! The state machines here hold every secret in memory and hand the caller
//! a [`MacSide`] / [`PhoneSide`] only when the pairing is complete: that is
//! the one moment anything may be persisted.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::digest::{digest, SHA256};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{self, Ed25519KeyPair, KeyPair};
use serde::{Deserialize, Serialize};

use crate::seal::{hkdf, Dir, FrameKeys};

/// The domain label in every pairing hash and signature.
pub const LABEL: &[u8] = b"baaz-pair/1";
/// How long a slot stays open, ms.
pub const SLOT_TTL_MS: u64 = 5 * 60 * 1000;

/// Why a pairing stopped. Every abort leaves nothing kept on either side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Abort {
    /// The slot's five minutes are over.
    Expired,
    /// p2's signature is not the Mac's in the QR: someone else answered.
    BadSignature,
    /// p3's key and nonce are not what p1 committed to.
    CommitMismatch,
    /// A confirm HMAC did not verify: the two sides derived different keys.
    BadConfirm,
    /// A person tapped "They don't match".
    Mismatch,
    /// A message out of order, or malformed.
    OutOfOrder,
}

mod b64 {
    use super::*;
    pub fn serialize<S: serde::Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&B64.encode(bytes))
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        B64.decode(text).map_err(serde::de::Error::custom)
    }
}

/// A message on the pairing socket. p1–p4 are clear (public values only);
/// p5 is a sealed frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum PairMsg {
    P1 {
        #[serde(with = "b64")]
        commit: Vec<u8>,
        device_name: String,
    },
    P2 {
        #[serde(with = "b64")]
        e_pub: Vec<u8>,
        #[serde(with = "b64")]
        n: Vec<u8>,
        #[serde(with = "b64")]
        sig: Vec<u8>,
    },
    P3 {
        #[serde(with = "b64")]
        e_pub: Vec<u8>,
        #[serde(with = "b64")]
        n: Vec<u8>,
    },
    P4 {
        #[serde(with = "b64")]
        mac: Vec<u8>,
    },
    P5 {
        /// A sealed frame (m2p) under the new pairing.
        frame: String,
    },
}

/// What p5 carries, sealed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct P5Body {
    #[serde(with = "b64")]
    confirm: Vec<u8>,
    pair_id: String,
    #[serde(with = "b64")]
    relay_token: Vec<u8>,
    mac_name: String,
}

/// The pairing link inside the QR (spec §2.3 step 1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairLink {
    /// The relay's URL.
    pub r: String,
    /// The Mac's id.
    pub m: String,
    /// The Mac's Ed25519 public key, b64url.
    pub k: String,
    /// The slot id, b64url.
    pub s: String,
    /// The slot token, b64url (only its hash reaches the relay).
    pub t: String,
    /// When the slot closes, unix ms.
    pub e: u64,
}

impl PairLink {
    /// The link at `origin` (the PWA's): the payload rides in the fragment.
    pub fn to_url(&self, origin: &str) -> String {
        let json = serde_json::to_vec(self).expect("a link encodes");
        format!("{}/pair#v1.{}", origin.trim_end_matches('/'), B64.encode(json))
    }

    /// Read a link back from its URL.
    pub fn from_url(url: &str) -> Option<Self> {
        let (_, fragment) = url.split_once("#v1.")?;
        serde_json::from_slice(&B64.decode(fragment).ok()?).ok()
    }

    fn bytes(field: &str) -> Option<Vec<u8>> {
        B64.decode(field).ok()
    }
}

/// A Mac's long-lived Ed25519 identity.
pub struct Identity {
    seed: [u8; 32],
    pair: Ed25519KeyPair,
}

/// Lower-case RFC 4648 base32, no padding.
fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::new();
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &byte in bytes {
        buffer = (buffer << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// The mac id for an Ed25519 public key: base32(SHA-256(pub))[..26].
pub fn mac_id_of(public: &[u8]) -> String {
    base32(digest(&SHA256, public).as_ref())[..26].to_owned()
}

fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    SystemRandom::new().fill(&mut out).expect("the system's random source");
    out
}

impl Identity {
    /// A new identity.
    pub fn generate() -> Self {
        Self::from_seed(random())
    }

    /// The identity a stored seed is.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed).expect("any 32 bytes are a seed");
        Self { seed, pair }
    }

    /// The seed, for the caller's secret store.
    pub fn seed(&self) -> [u8; 32] {
        self.seed
    }

    /// The public key.
    pub fn public(&self) -> Vec<u8> {
        self.pair.public_key().as_ref().to_vec()
    }

    /// The Mac's id.
    pub fn mac_id(&self) -> String {
        mac_id_of(&self.public())
    }

    /// Sign `message`.
    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        self.pair.sign(message).as_ref().to_vec()
    }
}

/// What both sides derive once p3 is in.
struct Derived {
    ss: Vec<u8>,
    th: Vec<u8>,
    k_pair: [u8; 32],
    k_conf: Vec<u8>,
    sas: [u8; 4],
}

/// The pairing transcript hash.
pub fn transcript(mac_id: &str, slot: &[u8], commit: &[u8], em_pub: &[u8], nm: &[u8], ep_pub: &[u8], np: &[u8]) -> Vec<u8> {
    let mut input = LABEL.to_vec();
    for part in [mac_id.as_bytes(), slot, commit, em_pub, nm, ep_pub, np] {
        input.extend_from_slice(part);
    }
    digest(&SHA256, &input).as_ref().to_vec()
}

/// `K_pair`, `K_conf` and the SAS bytes from the X25519 secret and `th`.
fn derive(ss: &[u8], th: Vec<u8>) -> Derived {
    let k_pair = hkdf(&th, ss, b"baaz-remote/1 pair", 32).try_into().expect("32 bytes");
    let k_conf = hkdf(&th, ss, b"confirm", 32);
    let sas = hkdf(&th, ss, b"sas", 4).try_into().expect("4 bytes");
    Derived { ss: ss.to_vec(), th, k_pair, k_conf, sas }
}

/// Public derivation steps, for the shared vectors: (K_pair, K_conf, SAS).
pub fn derive_for_vectors(ss: &[u8], th: &[u8]) -> ([u8; 32], Vec<u8>, [u8; 4]) {
    let d = derive(ss, th.to_vec());
    (d.k_pair, d.k_conf, d.sas)
}

/// HMAC-SHA256(`K_conf`, `who` ‖ `th`): the confirm each side sends.
pub fn confirm_tag(k_conf: &[u8], who: &[u8], th: &[u8]) -> Vec<u8> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, k_conf);
    let mut ctx = hmac::Context::with_key(&key);
    ctx.update(who);
    ctx.update(th);
    ctx.sign().as_ref().to_vec()
}

fn verify_tag(k_conf: &[u8], who: &[u8], th: &[u8], tag: &[u8]) -> bool {
    let key = hmac::Key::new(hmac::HMAC_SHA256, k_conf);
    let mut message = who.to_vec();
    message.extend_from_slice(th);
    hmac::verify(&key, &message, tag).is_ok()
}

fn agree(private: EphemeralPrivateKey, peer: &[u8]) -> Result<Vec<u8>, Abort> {
    agreement::agree_ephemeral(private, &UnparsedPublicKey::new(&X25519, peer), |ss| ss.to_vec()).map_err(|_| Abort::OutOfOrder)
}

fn ephemeral() -> (EphemeralPrivateKey, Vec<u8>) {
    let private = EphemeralPrivateKey::generate(&X25519, &SystemRandom::new()).expect("X25519 key");
    let public = private.compute_public_key().expect("its public key").as_ref().to_vec();
    (private, public)
}

/// The pairing the Mac keeps once both sides confirmed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacSide {
    pub pair_id: String,
    pub k_pair: [u8; 32],
    pub relay_token: Vec<u8>,
    pub device_name: String,
}

/// The pairing the phone keeps once p5 verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneSide {
    pub pair_id: String,
    pub k_pair: [u8; 32],
    pub relay_token: Vec<u8>,
    pub mac_id: String,
    pub mac_name: String,
    pub relay_url: String,
}

enum MacState {
    WaitP1,
    WaitP3 { private: EphemeralPrivateKey, em_pub: Vec<u8>, nm: Vec<u8>, commit: Vec<u8>, device_name: String },
    Confirming { derived: Derived, device_name: String, pressed: bool, phone_ok: bool },
    Done(MacSide),
    Aborted(Abort),
}

/// The Mac's side of one pairing slot.
pub struct MacPairing {
    mac_id: String,
    mac_name: String,
    slot: Vec<u8>,
    exp: u64,
    sig_key: Ed25519KeyPair,
    state: MacState,
}

impl MacPairing {
    /// Open a slot for `identity` on the relay at `relay_url`: the state
    /// machine and the link to show as a QR. The caller sends the relay
    /// `open_slot{slot_id, SHA256(token), exp}`.
    pub fn open(identity: &Identity, relay_url: &str, now: u64) -> (Self, PairLink) {
        let slot: [u8; 16] = random();
        let token: [u8; 32] = random();
        let exp = now + SLOT_TTL_MS;
        let link = PairLink {
            r: relay_url.to_owned(),
            m: identity.mac_id(),
            k: B64.encode(identity.public()),
            s: B64.encode(slot),
            t: B64.encode(token),
            e: exp,
        };
        let machine = Self {
            mac_id: identity.mac_id(),
            mac_name: String::new(),
            slot: slot.to_vec(),
            exp,
            sig_key: Ed25519KeyPair::from_seed_unchecked(&identity.seed()).expect("the identity's seed"),
            state: MacState::WaitP1,
        };
        (machine, link)
    }

    /// The name p5 tells the phone.
    pub fn with_name(mut self, name: &str) -> Self {
        self.mac_name = name.to_owned();
        self
    }

    fn abort(&mut self, why: Abort) -> Abort {
        self.state = MacState::Aborted(why);
        why
    }

    /// Take the phone's next message: what to answer, if anything.
    pub fn receive(&mut self, msg: PairMsg, now: u64) -> Result<Option<PairMsg>, Abort> {
        if let MacState::Aborted(why) = self.state {
            return Err(why);
        }
        if now > self.exp && !matches!(self.state, MacState::Done(_)) {
            return Err(self.abort(Abort::Expired));
        }
        match (std::mem::replace(&mut self.state, MacState::Aborted(Abort::OutOfOrder)), msg) {
            (MacState::WaitP1, PairMsg::P1 { commit, device_name }) if commit.len() == 32 => {
                let (private, em_pub) = ephemeral();
                let nm = random::<32>().to_vec();
                let mut signed = LABEL.to_vec();
                for part in [&self.slot, &commit, &em_pub, &nm] {
                    signed.extend_from_slice(part);
                }
                let sig = self.sig_key.sign(&signed).as_ref().to_vec();
                let reply = PairMsg::P2 { e_pub: em_pub.clone(), n: nm.clone(), sig };
                self.state = MacState::WaitP3 { private, em_pub, nm, commit, device_name };
                Ok(Some(reply))
            }
            (MacState::WaitP3 { private, em_pub, nm, commit, device_name }, PairMsg::P3 { e_pub, n }) => {
                let mut revealed = e_pub.clone();
                revealed.extend_from_slice(&n);
                if digest(&SHA256, &revealed).as_ref() != commit.as_slice() {
                    return Err(self.abort(Abort::CommitMismatch));
                }
                let ss = agree(private, &e_pub).map_err(|why| self.abort(why))?;
                let th = transcript(&self.mac_id, &self.slot, &commit, &em_pub, &nm, &e_pub, &n);
                self.state = MacState::Confirming { derived: derive(&ss, th), device_name, pressed: false, phone_ok: false };
                Ok(None)
            }
            (MacState::Confirming { derived, device_name, pressed, .. }, PairMsg::P4 { mac }) => {
                if !verify_tag(&derived.k_conf, b"phone", &derived.th, &mac) {
                    return Err(self.abort(Abort::BadConfirm));
                }
                self.state = MacState::Confirming { derived, device_name, pressed, phone_ok: true };
                self.maybe_finish()
            }
            _ => Err(self.abort(Abort::OutOfOrder)),
        }
    }

    /// The 4 SAS bytes to show as emoji, once p3 is in.
    pub fn sas(&self) -> Option<[u8; 4]> {
        match &self.state {
            MacState::Confirming { derived, .. } => Some(derived.sas),
            _ => None,
        }
    }

    /// The Mac's person tapped "These match" (`true`) or "They don't match".
    /// Returns p5 when the phone's confirm is already in.
    pub fn confirm(&mut self, matches: bool) -> Result<Option<PairMsg>, Abort> {
        if let MacState::Aborted(why) = self.state {
            return Err(why);
        }
        if !matches {
            return Err(self.abort(Abort::Mismatch));
        }
        match &mut self.state {
            MacState::Confirming { pressed, .. } => *pressed = true,
            _ => return Err(self.abort(Abort::OutOfOrder)),
        }
        self.maybe_finish()
    }

    fn maybe_finish(&mut self) -> Result<Option<PairMsg>, Abort> {
        let MacState::Confirming { pressed: true, phone_ok: true, .. } = &self.state else { return Ok(None) };
        let MacState::Confirming { derived, device_name, .. } = std::mem::replace(&mut self.state, MacState::Aborted(Abort::OutOfOrder))
        else {
            unreachable!("matched above")
        };
        let side = MacSide { pair_id: B64.encode(random::<16>()), k_pair: derived.k_pair, relay_token: random::<32>().to_vec(), device_name };
        let body = P5Body {
            confirm: confirm_tag(&derived.k_conf, b"mac", &derived.th),
            pair_id: side.pair_id.clone(),
            relay_token: side.relay_token.clone(),
            mac_name: self.mac_name.clone(),
        };
        let keys = FrameKeys::derive(&side.k_pair, &side.pair_id);
        let frame = keys.seal(Dir::M2p, 1, 1, &serde_json::to_vec(&body).expect("p5 encodes"));
        self.state = MacState::Done(side);
        Ok(Some(PairMsg::P5 { frame }))
    }

    /// The pairing to keep, once complete: the only moment to persist.
    pub fn finished(&self) -> Option<&MacSide> {
        match &self.state {
            MacState::Done(side) => Some(side),
            _ => None,
        }
    }
}

enum PhoneState {
    WaitP2 { private: EphemeralPrivateKey, ep_pub: Vec<u8>, np: Vec<u8>, commit: Vec<u8> },
    Confirming { derived: Derived, sent_p4: bool },
    Done(PhoneSide),
    Aborted(Abort),
}

/// The phone's side of one pairing (the PWA's, in Rust, for the sim and the
/// shared vectors).
pub struct PhonePairing {
    link: PairLink,
    state: PhoneState,
}

impl PhonePairing {
    /// Start from a scanned link: the state machine and p1.
    pub fn start(link: &PairLink, device_name: &str, now: u64) -> Result<(Self, PairMsg), Abort> {
        if now > link.e {
            return Err(Abort::Expired);
        }
        let (private, ep_pub) = ephemeral();
        let np = random::<32>().to_vec();
        let mut committed = ep_pub.clone();
        committed.extend_from_slice(&np);
        let commit = digest(&SHA256, &committed).as_ref().to_vec();
        let p1 = PairMsg::P1 { commit: commit.clone(), device_name: device_name.to_owned() };
        Ok((Self { link: link.clone(), state: PhoneState::WaitP2 { private, ep_pub, np, commit } }, p1))
    }

    fn abort(&mut self, why: Abort) -> Abort {
        self.state = PhoneState::Aborted(why);
        why
    }

    /// Take the Mac's next message: what to answer, if anything.
    pub fn receive(&mut self, msg: PairMsg) -> Result<Option<PairMsg>, Abort> {
        if let PhoneState::Aborted(why) = self.state {
            return Err(why);
        }
        match (std::mem::replace(&mut self.state, PhoneState::Aborted(Abort::OutOfOrder)), msg) {
            (PhoneState::WaitP2 { private, ep_pub, np, commit }, PairMsg::P2 { e_pub, n, sig }) => {
                let (Some(mac_pub), Some(slot)) = (PairLink::bytes(&self.link.k), PairLink::bytes(&self.link.s)) else {
                    return Err(self.abort(Abort::OutOfOrder));
                };
                let mut signed = LABEL.to_vec();
                for part in [&slot, &commit, &e_pub, &n] {
                    signed.extend_from_slice(part);
                }
                let verified = mac_id_of(&mac_pub) == self.link.m
                    && signature::UnparsedPublicKey::new(&signature::ED25519, &mac_pub).verify(&signed, &sig).is_ok();
                if !verified {
                    return Err(self.abort(Abort::BadSignature));
                }
                let ss = agree(private, &e_pub).map_err(|why| self.abort(why))?;
                let th = transcript(&self.link.m, &slot, &commit, &e_pub, &n, &ep_pub, &np);
                self.state = PhoneState::Confirming { derived: derive(&ss, th), sent_p4: false };
                Ok(Some(PairMsg::P3 { e_pub: ep_pub, n: np }))
            }
            (PhoneState::Confirming { derived, sent_p4: true }, PairMsg::P5 { frame }) => {
                let opened = crate::seal::peek_pair(&frame).and_then(|pair_id| {
                    FrameKeys::derive(&derived.k_pair, &pair_id).open(Dir::M2p, &frame).ok()
                });
                let body: Option<P5Body> = opened.and_then(|(_, plain)| serde_json::from_slice(&plain).ok());
                let Some(body) = body.filter(|b| verify_tag(&derived.k_conf, b"mac", &derived.th, &b.confirm)) else {
                    return Err(self.abort(Abort::BadConfirm));
                };
                self.state = PhoneState::Done(PhoneSide {
                    pair_id: body.pair_id,
                    k_pair: derived.k_pair,
                    relay_token: body.relay_token,
                    mac_id: self.link.m.clone(),
                    mac_name: body.mac_name,
                    relay_url: self.link.r.clone(),
                });
                Ok(None)
            }
            _ => Err(self.abort(Abort::OutOfOrder)),
        }
    }

    /// The 4 SAS bytes to show as emoji, once p2 verified.
    pub fn sas(&self) -> Option<[u8; 4]> {
        match &self.state {
            PhoneState::Confirming { derived, .. } => Some(derived.sas),
            _ => None,
        }
    }

    /// The phone's person tapped "These match" (`true`): p4. Or "They don't
    /// match": abort.
    pub fn confirm(&mut self, matches: bool) -> Result<Option<PairMsg>, Abort> {
        if let PhoneState::Aborted(why) = self.state {
            return Err(why);
        }
        if !matches {
            return Err(self.abort(Abort::Mismatch));
        }
        match &mut self.state {
            PhoneState::Confirming { derived, sent_p4 } if !*sent_p4 => {
                *sent_p4 = true;
                Ok(Some(PairMsg::P4 { mac: confirm_tag(&derived.k_conf, b"phone", &derived.th) }))
            }
            _ => Err(self.abort(Abort::OutOfOrder)),
        }
    }

    /// The pairing to keep, once p5 verified.
    pub fn finished(&self) -> Option<&PhoneSide> {
        match &self.state {
            PhoneState::Done(side) => Some(side),
            _ => None,
        }
    }
}

impl MacPairing {
    /// The X25519 secret, while the emoji show: read only by the test that
    /// records the shared pairing vectors. Never persisted or sent.
    #[doc(hidden)]
    pub fn shared_secret_for_vectors(&self) -> Option<Vec<u8>> {
        match &self.state {
            MacState::Confirming { derived, .. } => Some(derived.ss.clone()),
            _ => None,
        }
    }
}
