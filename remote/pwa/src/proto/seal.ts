// Frame sealing (spec §2.4): AES-256-GCM per direction, keys from K_pair by
// HKDF (salt = pair id), the clear header as AAD. A frame is
// {"s":"<b64 header>.<b64 nonce>.<b64 ciphertext+tag>"}. Mirrors seal.rs.
import { decode, encode, utf8 } from "./b64";
import { aesFrom, aesKey, aesOpen, aesSeal, hkdf, randomBytes } from "./crypto";

export type Dir = "m2p" | "p2m";

export interface Header {
  v: number;
  p: string;
  d: Dir;
  /** The sender epoch, as a decimal string: it can be wider than a JS number. */
  e: string;
  c: number;
}

export type OpenError = "malformed" | "wrong_pair" | "wrong_dir" | "forged";

export interface FrameKeys {
  pairId: string;
  m2p: CryptoKey;
  p2m: CryptoKey;
}

export function rawKey(kPair: Uint8Array, pairId: string, dir: Dir): Promise<Uint8Array> {
  return hkdf(utf8.encode(pairId), kPair, utf8.encode(`baaz-remote/1 ${dir}`), 32);
}

export async function frameKeys(kPair: Uint8Array, pairId: string): Promise<FrameKeys> {
  return {
    pairId,
    m2p: await aesKey(await rawKey(kPair, pairId, "m2p")),
    p2m: await aesKey(await rawKey(kPair, pairId, "p2m")),
  };
}

/** The frame keys from K_pair kept as a non-extractable HKDF base key. */
export async function frameKeysFromBase(base: CryptoKey, pairId: string): Promise<FrameKeys> {
  const salt = utf8.encode(pairId);
  return {
    pairId,
    m2p: await aesFrom(base, salt, utf8.encode("baaz-remote/1 m2p")),
    p2m: await aesFrom(base, salt, utf8.encode("baaz-remote/1 p2m")),
  };
}

/** The pair id in a sealed frame's clear header, before opening it. */
export function peekPair(frame: string): string | null {
  try {
    const s = (JSON.parse(frame) as { s?: unknown }).s;
    if (typeof s !== "string") return null;
    const header = JSON.parse(new TextDecoder().decode(decode(s.split(".")[0] ?? ""))) as { p?: unknown };
    return typeof header.p === "string" ? header.p : null;
  } catch {
    return null;
  }
}

export async function seal(
  keys: FrameKeys,
  dir: Dir,
  epoch: string,
  ctr: number,
  plain: Uint8Array,
  nonce: Uint8Array = randomBytes(12),
): Promise<string> {
  // Field order matches the Rust encoder, so a frame is byte-identical.
  const header: Header = { v: 1, p: keys.pairId, d: dir, e: epoch, c: ctr };
  const hdr = utf8.encode(JSON.stringify(header));
  const body = await aesSeal(keys[dir], nonce, hdr, plain);
  return JSON.stringify({ s: `${encode(hdr)}.${encode(nonce)}.${encode(body)}` });
}

export type Opened = { ok: true; header: Header; plain: Uint8Array } | { ok: false; error: OpenError };

function isHeader(h: unknown): h is Header {
  if (typeof h !== "object" || h === null) return false;
  const x = h as Record<string, unknown>;
  return typeof x.v === "number" && typeof x.p === "string" && (x.d === "m2p" || x.d === "p2m") && typeof x.e === "string" && typeof x.c === "number";
}

export async function open(keys: FrameKeys, expect: Dir, frame: string): Promise<Opened> {
  const fail = (error: OpenError): Opened => ({ ok: false, error });
  let hdr: Uint8Array, nonce: Uint8Array, body: Uint8Array;
  try {
    const s = (JSON.parse(frame) as { s?: unknown }).s;
    if (typeof s !== "string") return fail("malformed");
    const parts = s.split(".");
    if (parts.length !== 3) return fail("malformed");
    [hdr, nonce, body] = parts.map(decode) as [Uint8Array, Uint8Array, Uint8Array];
  } catch {
    return fail("malformed");
  }
  if (nonce.length !== 12) return fail("malformed");
  let header: unknown;
  try {
    header = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(hdr));
  } catch {
    return fail("forged");
  }
  if (!isHeader(header)) return fail("forged");
  if (header.p !== keys.pairId) return fail("wrong_pair");
  if (header.d !== expect) return fail("wrong_dir");
  if (header.v !== 1 || !/^\d+$/.test(header.e)) return fail("malformed");
  const plain = await aesOpen(keys[expect], nonce, hdr, body);
  return plain ? { ok: true, header, plain } : fail("forged");
}
