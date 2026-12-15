// A stand-in push service: checks the VAPID JWT the relay attached and
// decrypts the body with a test subscription's private key, as a browser
// would (RFC 8291 over RFC 8188, WebCrypto only).
import { fromB64url } from "../src/ids";

export interface TestSubscription {
  /** Uncompressed P-256 public key (65 bytes). */
  publicKey: Uint8Array;
  /** The private scalar d (32 bytes). */
  privateKey: Uint8Array;
  auth: Uint8Array;
}

export interface Received {
  claims: { aud: string; exp: number; sub: string };
  headers: Record<string, string>;
  plaintext: string;
}

const enc = new TextEncoder();
const cat = (...parts: Uint8Array[]) => {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) out.set(p, (at += p.length) - p.length);
  return out;
};

async function hkdf(salt: Uint8Array, ikm: Uint8Array, info: Uint8Array, len: number): Promise<Uint8Array> {
  const key = await crypto.subtle.importKey("raw", ikm, "HKDF", false, ["deriveBits"]);
  return new Uint8Array(await crypto.subtle.deriveBits({ name: "HKDF", hash: "SHA-256", salt, info }, key, len * 8));
}

function p256(raw: Uint8Array, d?: Uint8Array): JsonWebKey {
  const b64 = (b: Uint8Array) => btoa(String.fromCharCode(...b)).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
  return { kty: "EC", crv: "P-256", x: b64(raw.slice(1, 33)), y: b64(raw.slice(33)), ...(d ? { d: b64(d) } : {}) };
}

export async function decrypt(sub: TestSubscription, body: Uint8Array): Promise<string> {
  const salt = body.slice(0, 16);
  const idlen = body[20]!;
  const asPublic = body.slice(21, 21 + idlen);
  const uaPrivate = await crypto.subtle.importKey("jwk", p256(sub.publicKey, sub.privateKey), { name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
  const peer = await crypto.subtle.importKey("raw", asPublic, { name: "ECDH", namedCurve: "P-256" }, false, []);
  // The standard field is `public`; workers-types spells it `$public`.
  const algorithm = { name: "ECDH", public: peer } as unknown as SubtleCryptoDeriveKeyAlgorithm;
  const ecdh = new Uint8Array(await crypto.subtle.deriveBits(algorithm, uaPrivate, 256));
  const ikm = await hkdf(sub.auth, ecdh, cat(enc.encode("WebPush: info\0"), sub.publicKey, asPublic), 32);
  const cek = await hkdf(salt, ikm, enc.encode("Content-Encoding: aes128gcm\0"), 16);
  const nonce = await hkdf(salt, ikm, enc.encode("Content-Encoding: nonce\0"), 12);
  const key = await crypto.subtle.importKey("raw", cek, "AES-GCM", false, ["decrypt"]);
  const record = new Uint8Array(await crypto.subtle.decrypt({ name: "AES-GCM", iv: nonce }, key, body.slice(21 + idlen)));
  // Strip padding back to the last record's 0x02 delimiter.
  let end = record.length - 1;
  while (end >= 0 && record[end] === 0) end--;
  if (record[end] !== 2) throw new Error("no last-record delimiter");
  return new TextDecoder().decode(record.slice(0, end));
}

/** Checks a push request the relay made; throws on anything a push service would refuse. */
export async function receive(request: Request, sub: TestSubscription): Promise<Received> {
  const auth = request.headers.get("Authorization") ?? "";
  const m = /^vapid t=([^,\s]+),\s*k=([A-Za-z0-9_-]+)$/.exec(auth);
  if (!m) throw new Error("no VAPID authorization");
  const [head, claimsPart, sig] = m[1]!.split(".") as [string, string, string];
  const header = JSON.parse(new TextDecoder().decode(fromB64url(head)!)) as { typ: string; alg: string };
  if (header.alg !== "ES256" || header.typ !== "JWT") throw new Error("not an ES256 JWT");
  const key = await crypto.subtle.importKey("jwk", p256(fromB64url(m[2]!)!), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
  const ok = await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, fromB64url(sig)!, enc.encode(`${head}.${claimsPart}`));
  if (!ok) throw new Error("bad VAPID signature");
  const claims = JSON.parse(new TextDecoder().decode(fromB64url(claimsPart)!)) as Received["claims"];
  if (request.headers.get("Content-Encoding") !== "aes128gcm") throw new Error("not aes128gcm");
  const headers: Record<string, string> = {};
  request.headers.forEach((v, k) => (headers[k] = v));
  return { claims, headers, plaintext: await decrypt(sub, new Uint8Array(await request.arrayBuffer())) };
}
