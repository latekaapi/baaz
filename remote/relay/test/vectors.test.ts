// The Mac's Rust frames (baaz-remote's relay module, recorded in
// protocol/vectors/relay.json) are what this relay accepts.
import { describe, expect, it } from "vitest";
import vectors from "../../protocol/vectors/relay.json";
import { allowMessage, fromB64url, macIdOf, tokenHash } from "../src/ids";
import { connectMac, type TestMac } from "./helpers";

/** The vectors' Mac: Ed25519 from the seed [5; 32], as PKCS#8. */
async function vectorMac(): Promise<TestMac> {
  const pkcs8 = new Uint8Array([...[0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20], ...new Array(32).fill(5)]);
  const privateKey = await crypto.subtle.importKey("pkcs8", pkcs8, { name: "Ed25519" }, true, ["sign"]);
  const auth = JSON.parse(vectors.auth) as { mac_pub: string };
  const pub = fromB64url(auth.mac_pub)!;
  const publicKey = await crypto.subtle.importKey("raw", pub, { name: "Ed25519" }, true, ["verify"]);
  return { id: await macIdOf(pub), pub, keys: { privateKey, publicKey } };
}

describe("rust relay frames", () => {
  it("auth signs label ‖ mac id ‖ challenge with the key whose id is the mac id", async () => {
    const auth = JSON.parse(vectors.auth) as { t: string; mac_pub: string; sig: string; enroll: string };
    const pub = fromB64url(auth.mac_pub)!;
    expect(await macIdOf(pub)).toBe(vectors.mac_id);
    const key = await crypto.subtle.importKey("raw", pub, { name: "Ed25519" }, false, ["verify"]);
    const signed = new Uint8Array([...new TextEncoder().encode(`baaz-relay/1${vectors.mac_id}`), ...fromB64url(vectors.challenge)!]);
    expect(await crypto.subtle.verify("Ed25519", key, fromB64url(auth.sig)!, signed)).toBe(true);
    expect(auth).toMatchObject({ t: "auth", enroll: "enroll-secret" });
  });

  it("allow-list text and frame match", async () => {
    const allow = JSON.parse(vectors.allow) as { version: number; entries: { pair_id: string; token_hash: string }[] };
    expect(allowMessage(vectors.mac_id, allow.version, allow.entries)).toBe(vectors.allow_message);
    expect(allow.entries.map((e) => e.pair_id)).toEqual(["pair-b", "pair-a"]);
  });

  it("the relay accepts the Rust set_allow frame verbatim", async () => {
    const m = await connectMac(await vectorMac());
    m.send(vectors.allow);
    m.send({ t: "ping" });
    expect(await m.next()).toMatchObject({ t: "pong" });
    // And refuses it a second time: same version.
    m.send(vectors.allow);
    expect(await m.next()).toMatchObject({ t: "relay_error", code: "stale_allow" });
  });

  it("open_slot hashes the token as the relay does", async () => {
    const slot = JSON.parse(vectors.open_slot) as { token_hash: string };
    expect(slot.token_hash).toBe(await tokenHash("slot-token"));
  });
});
