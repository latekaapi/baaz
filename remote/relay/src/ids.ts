// Ids and hashes the relay checks. The Mac's id is the first 26 characters
// of the lowercase base32 of SHA-256(public key), as baaz-remote computes it.

const ALPHABET = "abcdefghijklmnopqrstuvwxyz234567";

export function base32(bytes: Uint8Array): string {
  let out = "";
  let acc = 0;
  let bits = 0;
  for (const b of bytes) {
    acc = (acc << 8) | b;
    bits += 8;
    while (bits >= 5) {
      out += ALPHABET[(acc >>> (bits - 5)) & 31];
      bits -= 5;
    }
  }
  if (bits > 0) out += ALPHABET[(acc << (5 - bits)) & 31];
  return out;
}

export async function sha256(bytes: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
}

export async function macIdOf(publicKey: Uint8Array): Promise<string> {
  return base32(await sha256(publicKey)).slice(0, 26);
}

export function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

/** Hex SHA-256 of a token's text: what the allow-list and slots hold. */
export async function tokenHash(token: string): Promise<string> {
  return hex(await sha256(new TextEncoder().encode(token)));
}

/** Equal hex hashes, compared in constant time. */
export function sameHash(a: string, b: string): boolean {
  const x = new TextEncoder().encode(a);
  const y = new TextEncoder().encode(b);
  return x.length === y.length && crypto.subtle.timingSafeEqual(x, y);
}

export function b64url(bytes: Uint8Array): string {
  let s = "";
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
}

export function fromB64url(text: string): Uint8Array | null {
  if (!/^[A-Za-z0-9_-]*$/.test(text)) return null;
  const std = text.replaceAll("-", "+").replaceAll("_", "/");
  try {
    return Uint8Array.from(atob(std + "=".repeat((4 - (std.length % 4)) % 4)), (c) => c.charCodeAt(0));
  } catch {
    return null;
  }
}

export const MAC_ID = /^[a-z2-7]{26}$/;
export const PAIR_ID = /^[A-Za-z0-9_-]{1,64}$/;

/**
 * What the Mac signs for an allow-list: its id, the version and each entry
 * sorted by pair id, one per line (protocol/relay.md).
 */
export function allowMessage(macId: string, version: number, entries: { pair_id: string; token_hash: string }[]): string {
  const lines = [...entries].sort((a, b) => (a.pair_id < b.pair_id ? -1 : a.pair_id > b.pair_id ? 1 : 0)).map((e) => `${e.pair_id} ${e.token_hash}\n`);
  return `baaz-allow/1\n${macId}\n${version}\n${lines.join("")}`;
}
