// The phone's pairing pieces against the Rust vectors: the link, the Mac
// id, X25519 in WebCrypto, and frame keys kept non-extractable.
import { describe, expect, it } from "vitest";
import vectors from "../../protocol/vectors/pairing.json";
import { decode } from "../src/proto/b64";
import { hkdfBase, x25519, x25519Agree } from "../src/proto/crypto";
import { macIdOf } from "../src/proto/ids";
import { linkText, parseLink } from "../src/proto/link";
import { frameKeys, frameKeysFromBase, open, seal } from "../src/proto/seal";

describe("pairing on the phone", () => {
  it("reads the link the Mac prints, and nothing else", () => {
    expect(parseLink(vectors.link_url)).toEqual(vectors.link);
    expect(linkText(vectors.link, "https://app.test")).toBe(vectors.link_url);
    expect(parseLink("https://app.test/pair")).toBeNull();
    expect(parseLink("https://app.test/pair#v1.bm90IGpzb24")).toBeNull();
    const bad = (patch: Record<string, unknown>) => linkText({ ...vectors.link, ...patch } as never, "https://x");
    expect(parseLink(bad({ r: "https://relay.test" }))).toBeNull();
    expect(parseLink(bad({ m: "UPPER" }))).toBeNull();
    expect(parseLink(bad({ t: "not/base64" }))).toBeNull();
    expect(parseLink(bad({ e: "soon" }))).toBeNull();
  });

  it("derives the Mac id from its key as Rust does", async () => {
    expect(await macIdOf(decode(vectors.mac_pub))).toBe(vectors.mac_id);
  });

  it("two WebCrypto X25519 keys agree", async () => {
    const [a, b] = [await x25519(), await x25519()];
    const ab = await x25519Agree(a.privateKey, b.publicKey);
    expect(ab).toEqual(await x25519Agree(b.privateKey, a.publicKey));
    expect(ab.length).toBe(32);
  });

  it("frame keys from the stored base key match those from the bytes, and cannot be read", async () => {
    const kPair = decode(vectors.derived.k_pair);
    const base = await hkdfBase(kPair);
    expect(base.extractable).toBe(false);
    await expect(crypto.subtle.exportKey("raw", base)).rejects.toThrow();
    const stored = await frameKeysFromBase(base, "pair-1");
    expect(stored.m2p.extractable).toBe(false);
    const fromBytes = await frameKeys(kPair, "pair-1");
    const frame = await seal(fromBytes, "m2p", "1", 1, new TextEncoder().encode("hello"));
    const opened = await open(stored, "m2p", frame);
    expect(opened.ok && new TextDecoder().decode(opened.plain)).toBe("hello");
  });
});
