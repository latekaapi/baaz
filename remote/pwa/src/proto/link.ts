// The pairing link the Mac shows as a QR code (spec §2.3):
// https://<app>/pair#v1.<base64url JSON {r, m, k, s, t, e}>. The fragment
// never reaches a server.
import { decode, utf8 } from "./b64";

export interface PairLink {
  /** The relay, ws:// or wss://. */
  r: string;
  /** The Mac's id. */
  m: string;
  /** The Mac's Ed25519 public key. */
  k: string;
  /** The slot id. */
  s: string;
  /** The slot token. */
  t: string;
  /** Expiry, unix ms. */
  e: number;
}

const B64 = /^[A-Za-z0-9_-]+$/;

export function parseLink(text: string): PairLink | null {
  const at = text.indexOf("#v1.");
  if (at < 0) return null;
  try {
    const v = JSON.parse(new TextDecoder().decode(decode(text.slice(at + 4)))) as Record<string, unknown>;
    const { r, m, k, s, t, e } = v;
    if (typeof r !== "string" || !/^wss?:\/\/[^\s/]+/.test(r)) return null;
    if (typeof m !== "string" || !/^[a-z2-7]{26}$/.test(m)) return null;
    for (const field of [k, s, t]) if (typeof field !== "string" || !B64.test(field)) return null;
    if (typeof e !== "number" || !Number.isSafeInteger(e)) return null;
    return { r: r.replace(/\/+$/, ""), m, k: k as string, s: s as string, t: t as string, e };
  } catch {
    return null;
  }
}

export function linkText(link: PairLink, origin: string): string {
  const json = utf8.encode(JSON.stringify(link));
  let s = "";
  for (const b of json) s += String.fromCharCode(b);
  return `${origin}/pair#v1.${btoa(s).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "")}`;
}
