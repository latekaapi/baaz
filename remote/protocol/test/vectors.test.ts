// The phone derives the same keys, confirms and emoji as the Mac from the
// same recorded exchange, and opens and seals the same frames.
// Vectors are written by baaz-remote's tests (tests/sas.rs, tests/seal.rs).
import { describe, expect, it } from "vitest";
import pairing from "../vectors/pairing.json";
import sealVectors from "../vectors/seal.json";
import { decode, encode, equal, utf8 } from "../../pwa/src/proto/b64";
import { ed25519Verify } from "../../pwa/src/proto/crypto";
import { commitOf, confirmHolds, confirmTag, derive, signedByMac, transcript } from "../../pwa/src/proto/pairing";
import { SAS_TABLE, sasEmoji } from "../../pwa/src/proto/sas";
import { frameKeys, open, rawKey, seal, type Dir } from "../../pwa/src/proto/seal";

describe("sas table", () => {
  it("has 256 distinct single-code-point emoji with names", () => {
    expect(SAS_TABLE).toHaveLength(256);
    expect(new Set(SAS_TABLE.map((e) => e.emoji)).size).toBe(256);
    for (const { emoji, name } of SAS_TABLE) {
      expect([...emoji]).toHaveLength(1);
      expect(name.length).toBeGreaterThan(0);
    }
  });
});

describe("pairing vectors", () => {
  const x = {
    macId: pairing.mac_id,
    slot: decode(pairing.slot),
    commit: decode(pairing.commit),
    emPub: decode(pairing.em_pub),
    nm: decode(pairing.nm),
    epPub: decode(pairing.ep_pub),
    np: decode(pairing.np),
  };

  it("checks the commit and the Mac's signature", async () => {
    expect(equal(await commitOf(x.epPub, x.np), x.commit)).toBe(true);
    expect(await ed25519Verify(decode(pairing.mac_pub), signedByMac(x), decode(pairing.sig))).toBe(true);
    const forged = decode(pairing.sig);
    forged[0]! ^= 1;
    expect(await ed25519Verify(decode(pairing.mac_pub), signedByMac(x), forged)).toBe(false);
  });

  it("derives the Mac's transcript, keys, confirms and emoji", async () => {
    const th = await transcript(x);
    expect(encode(th)).toBe(pairing.derived.th);
    const d = await derive(decode(pairing.ss), th);
    expect(encode(d.kPair)).toBe(pairing.derived.k_pair);
    expect(encode(d.kConf)).toBe(pairing.derived.k_conf);
    expect(Array.from(d.sas)).toEqual(pairing.sas);
    expect(sasEmoji(d.sas).map((e) => e.emoji)).toEqual(pairing.emoji);
    expect(encode(await confirmTag(d.kConf, "phone", th))).toBe(pairing.derived.p4);
    expect(await confirmHolds(d.kConf, "mac", th, decode(pairing.derived.p5_confirm))).toBe(true);
    expect(await confirmHolds(d.kConf, "phone", th, decode(pairing.derived.p5_confirm))).toBe(false);
  });
});

describe("seal vectors", () => {
  const kPair = decode(sealVectors.k_pair);

  it("derives the per-direction keys", async () => {
    expect(encode(await rawKey(kPair, sealVectors.pair_id, "m2p"))).toBe(sealVectors.k_m2p);
    expect(encode(await rawKey(kPair, sealVectors.pair_id, "p2m"))).toBe(sealVectors.k_p2m);
  });

  it("opens the Mac's frames and seals byte-identical ones", async () => {
    const keys = await frameKeys(kPair, sealVectors.pair_id);
    for (const f of sealVectors.frames) {
      const dir = f.dir as Dir;
      const opened = await open(keys, dir, f.frame);
      expect(opened.ok && new TextDecoder().decode(opened.plain)).toBe(f.plaintext);
      expect(opened.ok && opened.header.e).toBe(f.epoch);
      expect(await seal(keys, dir, f.epoch, f.ctr, utf8.encode(f.plaintext), decode(f.nonce))).toBe(f.frame);
    }
  });

  it("refuses a flipped bit, another pairing and the wrong direction", async () => {
    const keys = await frameKeys(kPair, sealVectors.pair_id);
    const f = sealVectors.frames[0]!;
    const [hdr, nonce, body] = (JSON.parse(f.frame) as { s: string }).s.split(".") as [string, string, string];
    const bytes = decode(body);
    bytes[0]! ^= 1;
    const flipped = JSON.stringify({ s: `${hdr}.${nonce}.${encode(bytes)}` });
    expect(await open(keys, f.dir as Dir, flipped)).toEqual({ ok: false, error: "forged" });
    const other = await frameKeys(kPair, "pair-2");
    expect(await open(other, f.dir as Dir, f.frame)).toEqual({ ok: false, error: "wrong_pair" });
    expect(await open(keys, f.dir === "m2p" ? "p2m" : "m2p", f.frame)).toEqual({ ok: false, error: "wrong_dir" });
    expect(await open(keys, f.dir as Dir, "{\"s\":\"a.b\"}")).toEqual({ ok: false, error: "malformed" });
  });
});
