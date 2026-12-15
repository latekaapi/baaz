// The Mac's id: the first 26 characters of the lowercase base32 of
// SHA-256(its Ed25519 public key), as baaz-remote and the relay compute it.
import { sha256 } from "./crypto";

const ALPHABET = "abcdefghijklmnopqrstuvwxyz234567";

export function base32(bytes: Uint8Array): string {
  let out = "";
  let acc = 0;
  let bits = 0;
  for (const b of bytes) {
    acc = ((acc << 8) | b) & 0xffff;
    bits += 8;
    while (bits >= 5) {
      out += ALPHABET[(acc >>> (bits - 5)) & 31];
      bits -= 5;
    }
  }
  if (bits > 0) out += ALPHABET[(acc << (5 - bits)) & 31];
  return out;
}

export async function macIdOf(publicKey: Uint8Array): Promise<string> {
  return base32(await sha256(publicKey)).slice(0, 26);
}
