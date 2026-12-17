// The primitives the phone composes, all from WebCrypto: no hand-rolled
// crypto. Byte arrays in, byte arrays out.

const subtle = globalThis.crypto.subtle;

function buf(bytes: Uint8Array): ArrayBuffer {
  return bytes.slice().buffer as ArrayBuffer;
}

export async function sha256(data: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await subtle.digest("SHA-256", buf(data)));
}

/** HKDF-SHA256 (extract then expand), `len` bytes. */
export async function hkdf(salt: Uint8Array, ikm: Uint8Array, info: Uint8Array, len: number): Promise<Uint8Array> {
  const key = await subtle.importKey("raw", buf(ikm), "HKDF", false, ["deriveBits"]);
  const bits = await subtle.deriveBits({ name: "HKDF", hash: "SHA-256", salt: buf(salt), info: buf(info) }, key, len * 8);
  return new Uint8Array(bits);
}

async function hmacKey(key: Uint8Array, usage: "sign" | "verify"): Promise<CryptoKey> {
  return subtle.importKey("raw", buf(key), { name: "HMAC", hash: "SHA-256" }, false, [usage]);
}

export async function hmac(key: Uint8Array, message: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await subtle.sign("HMAC", await hmacKey(key, "sign"), buf(message)));
}

/** Constant-time check of an HMAC-SHA256 tag (WebCrypto's verify). */
export async function hmacVerify(key: Uint8Array, message: Uint8Array, tag: Uint8Array): Promise<boolean> {
  return subtle.verify("HMAC", await hmacKey(key, "verify"), buf(tag), buf(message));
}

export async function ed25519Verify(publicKey: Uint8Array, message: Uint8Array, signature: Uint8Array): Promise<boolean> {
  const key = await subtle.importKey("raw", buf(publicKey), { name: "Ed25519" }, false, ["verify"]);
  return subtle.verify("Ed25519", key, buf(signature), buf(message));
}

export async function aesKey(raw: Uint8Array): Promise<CryptoKey> {
  return subtle.importKey("raw", buf(raw), "AES-GCM", false, ["encrypt", "decrypt"]);
}

export async function aesSeal(key: CryptoKey, nonce: Uint8Array, aad: Uint8Array, plain: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await subtle.encrypt({ name: "AES-GCM", iv: buf(nonce), additionalData: buf(aad) }, key, buf(plain)));
}

/** Null when the tag does not verify. */
export async function aesOpen(key: CryptoKey, nonce: Uint8Array, aad: Uint8Array, sealed: Uint8Array): Promise<Uint8Array | null> {
  try {
    return new Uint8Array(await subtle.decrypt({ name: "AES-GCM", iv: buf(nonce), additionalData: buf(aad) }, key, buf(sealed)));
  } catch {
    return null;
  }
}

export function randomBytes(n: number): Uint8Array {
  return globalThis.crypto.getRandomValues(new Uint8Array(n));
}

/** K_pair as a non-extractable HKDF base key: the bytes cannot be read back. */
export async function hkdfBase(raw: Uint8Array): Promise<CryptoKey> {
  return subtle.importKey("raw", buf(raw), "HKDF", false, ["deriveKey", "deriveBits"]);
}

/** A non-extractable AES-256-GCM key derived from an HKDF base key. */
export async function aesFrom(base: CryptoKey, salt: Uint8Array, info: Uint8Array): Promise<CryptoKey> {
  return subtle.deriveKey({ name: "HKDF", hash: "SHA-256", salt: buf(salt), info: buf(info) }, base, { name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]);
}

export interface X25519Pair {
  privateKey: CryptoKey;
  publicKey: Uint8Array;
}

export async function x25519(): Promise<X25519Pair> {
  const pair = (await subtle.generateKey({ name: "X25519" }, false, ["deriveBits"])) as CryptoKeyPair;
  return { privateKey: pair.privateKey, publicKey: new Uint8Array(await subtle.exportKey("raw", pair.publicKey)) };
}

/** The X25519 shared secret with a peer's raw public key. */
export async function x25519Agree(privateKey: CryptoKey, peer: Uint8Array): Promise<Uint8Array> {
  const pub = await subtle.importKey("raw", buf(peer), { name: "X25519" }, false, []);
  const algorithm = { name: "X25519", public: pub } as unknown as EcdhKeyDeriveParams;
  return new Uint8Array(await subtle.deriveBits(algorithm, privateKey, 256));
}

/** Whether this browser has what pairing needs (Chrome 133+ for X25519, 137+ for Ed25519). */
export async function pairingSupported(): Promise<boolean> {
  try {
    await subtle.generateKey({ name: "X25519" }, false, ["deriveBits"]);
    await subtle.importKey("raw", new Uint8Array(32).fill(1), { name: "Ed25519" }, false, ["verify"]);
    return true;
  } catch {
    return false;
  }
}
