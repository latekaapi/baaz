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
