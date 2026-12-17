// Spec §7.2 item 7, push confidentiality: what the relay holds cannot read a
// push, only the subscription's own key can, and nothing of a push stays.
import { afterEach, describe, expect, it, vi } from "vitest";
import vectors from "../../protocol/vectors/push.json";
import { env, runInDurableObject } from "cloudflare:test";
import { b64url, fromB64url } from "../src/ids";
import { connectMac, newMac } from "./helpers";
import { decrypt, receive, type TestSubscription } from "./mock-push";

const sub: TestSubscription = {
  publicKey: fromB64url(vectors.ua_public)!,
  privateKey: fromB64url(vectors.ua_private)!,
  auth: fromB64url(vectors.auth)!,
};
const ENDPOINT = "https://fcm.googleapis.com/fcm/send/security-subscription";

afterEach(() => vi.restoreAllMocks());

/** A P-256 key pair as raw public point and private scalar. */
async function p256Pair(): Promise<{ publicKey: Uint8Array; privateKey: Uint8Array }> {
  const pair = (await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"])) as CryptoKeyPair;
  const raw = new Uint8Array((await crypto.subtle.exportKey("raw", pair.publicKey)) as ArrayBuffer);
  const jwk = (await crypto.subtle.exportKey("jwk", pair.privateKey)) as JsonWebKey;
  return { publicKey: raw, privateKey: fromB64url(jwk.d!)! };
}

describe("security", () => {
  it("push_confidentiality", async () => {
    const posted: Promise<{ body: Uint8Array; plaintext: string }>[] = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const request = new Request(input, init);
      const copy = request.clone();
      posted.push(
        Promise.all([copy.arrayBuffer(), receive(request, sub)]).then(([body, got]) => ({ body: new Uint8Array(body), plaintext: got.plaintext })),
      );
      return new Response(null, { status: 201 });
    });
    const mac = await newMac();
    const m = await connectMac(mac);
    m.send({ t: "push", id: "n-sec", pair_id: "a", endpoint: ENDPOINT, ttl: 600, urgency: "high", topic: "s1hash", body: vectors.body });
    for (;;) if ((await m.next()).t === "push_result") break;
    const { body, plaintext } = await posted[0]!;

    // The push service gets the Mac's ciphertext unchanged, and only the subscription's key opens it.
    expect(b64url(body)).toBe(vectors.body);
    expect(plaintext).toBe(vectors.plaintext);
    // The relay's own key pair (VAPID) cannot open it, even given the subscription's auth secret.
    const relayKey: TestSubscription = { publicKey: fromB64url(env.VAPID_PUBLIC)!, privateKey: fromB64url(env.VAPID_PRIVATE)!, auth: sub.auth };
    await expect(decrypt(relayKey, body)).rejects.toThrow();
    // Nor can any other P-256 key.
    await expect(decrypt({ ...(await p256Pair()), auth: sub.auth }, body)).rejects.toThrow();

    // Nothing of the push stays in the room: no body, no endpoint, no subscription key.
    const stored = await runInDurableObject(env.MAC_ROOM.get(env.MAC_ROOM.idFromName(mac.id)), async (_, state) =>
      JSON.stringify([...(await state.storage.list()).entries()]),
    );
    for (const needle of [vectors.body.slice(0, 32), ENDPOINT, "security-subscription", vectors.auth, vectors.ua_public.slice(0, 32), vectors.plaintext]) {
      expect(stored, `stored: ${needle}`).not.toContain(needle);
    }
  });
});
