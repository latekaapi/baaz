//! Sealed frames (spec §2.4): AES-256-GCM under per-direction keys derived
//! from K_pair, the clear header as AAD. Any flipped bit in header, nonce or
//! ciphertext drops the frame, as does a frame for another pairing or the
//! wrong direction. The vectors in remote/protocol/vectors/seal.json are
//! what the TypeScript side checks against.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use baaz_remote::seal::{Dir, FrameKeys, OpenError};

const K: [u8; 32] = [7; 32];
const EPOCH: u64 = (1_765_800_000_000 << 16) | 0xbeef;

fn segments(frame: &str) -> Vec<Vec<u8>> {
    let v: serde_json::Value = serde_json::from_str(frame).unwrap();
    v["s"].as_str().unwrap().split('.').map(|s| B64.decode(s).unwrap()).collect()
}

fn join(parts: &[Vec<u8>]) -> String {
    let s: Vec<String> = parts.iter().map(|p| B64.encode(p)).collect();
    serde_json::json!({ "s": s.join(".") }).to_string()
}

#[test]
fn round_trip_each_direction() {
    let keys = FrameKeys::derive(&K, "pair-1");
    for dir in [Dir::M2p, Dir::P2m] {
        let frame = keys.seal(dir, EPOCH, 3, b"{\"t\":\"hello\"}");
        let (hdr, body) = keys.open(dir, &frame).unwrap();
        assert_eq!((hdr.v, hdr.p.as_str(), hdr.d, hdr.c), (1, "pair-1", dir, 3));
        assert_eq!(hdr.e, EPOCH.to_string(), "the epoch travels as a decimal string (exact in JS)");
        assert_eq!(body, b"{\"t\":\"hello\"}");
    }
}

#[test]
fn tampered_header_rejected() {
    let keys = FrameKeys::derive(&K, "pair-1");
    let mut parts = segments(&keys.seal(Dir::M2p, EPOCH, 3, b"approve"));
    // Raise the counter in the clear header: a relay replaying under a new ctr.
    let hdr = String::from_utf8(parts[0].clone()).unwrap().replace("\"c\":3", "\"c\":4");
    parts[0] = hdr.into_bytes();
    assert_eq!(keys.open(Dir::M2p, &join(&parts)), Err(OpenError::Forged));
}

#[test]
fn tampered_nonce_or_ciphertext_rejected() {
    let keys = FrameKeys::derive(&K, "pair-1");
    let parts = segments(&keys.seal(Dir::P2m, EPOCH, 9, b"decide a-1 once"));
    for (segment, bit) in [(1, 0), (2, 0), (2, 7)] {
        let mut flipped = parts.clone();
        flipped[segment][bit / 8] ^= 1 << (bit % 8);
        assert_eq!(keys.open(Dir::P2m, &join(&flipped)), Err(OpenError::Forged), "segment {segment} bit {bit}");
    }
    let last = parts[2].len() - 1;
    let mut tag = parts.clone();
    tag[2][last] ^= 0x80;
    assert_eq!(keys.open(Dir::P2m, &join(&tag)), Err(OpenError::Forged), "the tag");
}

#[test]
fn other_pairing_or_direction_rejected() {
    let mine = FrameKeys::derive(&K, "pair-1");
    let other = FrameKeys::derive(&[8; 32], "pair-2");
    let frame = other.seal(Dir::P2m, EPOCH, 1, b"x");
    assert_eq!(mine.open(Dir::P2m, &frame), Err(OpenError::WrongPair));
    // The same key under another pair id is another key.
    let renamed = FrameKeys::derive(&K, "pair-2");
    let frame = renamed.seal(Dir::P2m, EPOCH, 1, b"x");
    assert_eq!(mine.open(Dir::P2m, &frame), Err(OpenError::WrongPair));
    // A frame reflected back the other way.
    let frame = mine.seal(Dir::M2p, EPOCH, 1, b"x");
    assert_eq!(mine.open(Dir::P2m, &frame), Err(OpenError::WrongDir));
    assert_eq!(mine.open(Dir::P2m, "{\"s\":\"not-a-frame\"}"), Err(OpenError::Malformed));
    assert_eq!(mine.open(Dir::P2m, "garbage"), Err(OpenError::Malformed));
}

#[test]
fn seal_vectors_match() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../remote/protocol/vectors/seal.json");
    let keys = FrameKeys::derive(&K, "pair-1");
    let (k_m2p, k_p2m) = keys.key_bytes();
    let frames: Vec<serde_json::Value> = [(Dir::M2p, 1u64, [1u8; 12], "{\"t\":\"hello\"}"), (Dir::P2m, 2, [2; 12], "{\"t\":\"bye\"}")]
        .iter()
        .map(|(dir, ctr, nonce, plain)| {
            serde_json::json!({
                "dir": dir, "epoch": EPOCH.to_string(), "ctr": ctr, "nonce": B64.encode(nonce), "plaintext": plain,
                "frame": keys.seal_with_nonce(*dir, EPOCH, *ctr, plain.as_bytes(), *nonce),
            })
        })
        .collect();
    let vectors = serde_json::json!({
        "k_pair": B64.encode(K), "pair_id": "pair-1",
        "info_m2p": "baaz-remote/1 m2p", "info_p2m": "baaz-remote/1 p2m",
        "k_m2p": B64.encode(k_m2p), "k_p2m": B64.encode(k_p2m),
        "frames": frames,
    });
    let text = serde_json::to_string_pretty(&vectors).unwrap() + "\n";
    if std::env::var("BAAZ_REMOTE_WRITE_VECTORS").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &text).unwrap();
    }
    let on_disk = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing vectors: {}", path.display()));
    assert_eq!(on_disk, text, "seal.json is stale");
    for frame in vectors["frames"].as_array().unwrap() {
        let dir = if frame["dir"] == "m2p" { Dir::M2p } else { Dir::P2m };
        let (_, body) = keys.open(dir, frame["frame"].as_str().unwrap()).unwrap();
        assert_eq!(body, frame["plaintext"].as_str().unwrap().as_bytes());
    }
}
