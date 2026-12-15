// The derivation half of pairing (spec §2.3): the transcript hash, the keys
// and SAS from the X25519 secret, and the confirm tags. The same steps as
// baaz-remote's pairing.rs, checked against remote/protocol/vectors/pairing.json.
import { concat, utf8 } from "./b64";
import { hkdf, hmac, hmacVerify, sha256 } from "./crypto";

export const LABEL = utf8.encode("baaz-pair/1");

export interface Exchange {
  macId: string;
  slot: Uint8Array;
  commit: Uint8Array;
  emPub: Uint8Array;
  nm: Uint8Array;
  epPub: Uint8Array;
  np: Uint8Array;
}

/** What the Mac signs in p2: label ‖ slot ‖ commit ‖ eM ‖ nM. */
export function signedByMac(x: Pick<Exchange, "slot" | "commit" | "emPub" | "nm">): Uint8Array {
  return concat(LABEL, x.slot, x.commit, x.emPub, x.nm);
}

/** The commit the phone sends in p1: SHA256(eP ‖ nP). */
export function commitOf(epPub: Uint8Array, np: Uint8Array): Promise<Uint8Array> {
  return sha256(concat(epPub, np));
}

export function transcript(x: Exchange): Promise<Uint8Array> {
  return sha256(concat(LABEL, utf8.encode(x.macId), x.slot, x.commit, x.emPub, x.nm, x.epPub, x.np));
}

export interface Derived {
  kPair: Uint8Array;
  kConf: Uint8Array;
  sas: Uint8Array;
}

export async function derive(ss: Uint8Array, th: Uint8Array): Promise<Derived> {
  return {
    kPair: await hkdf(th, ss, utf8.encode("baaz-remote/1 pair"), 32),
    kConf: await hkdf(th, ss, utf8.encode("confirm"), 32),
    sas: await hkdf(th, ss, utf8.encode("sas"), 4),
  };
}

export type Who = "mac" | "phone";

/** HMAC-SHA256(K_conf, who ‖ th). */
export function confirmTag(kConf: Uint8Array, who: Who, th: Uint8Array): Promise<Uint8Array> {
  return hmac(kConf, concat(utf8.encode(who), th));
}

export function confirmHolds(kConf: Uint8Array, who: Who, th: Uint8Array, tag: Uint8Array): Promise<boolean> {
  return hmacVerify(kConf, concat(utf8.encode(who), th), tag);
}
