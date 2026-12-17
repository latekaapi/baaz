// A push the Mac encrypted reaches the push service with a valid VAPID JWT
// and decrypts with the subscription's key; the relay posts only to known
// push services and tells the Mac when a subscription is gone.
import { afterEach, describe, expect, it, vi } from "vitest";
import vectors from "../../protocol/vectors/push.json";
import { SELF } from "cloudflare:test";
import { fromB64url } from "../src/ids";
import { allowedEndpoint, send, vapidReady } from "../src/push";
import { env } from "cloudflare:test";
import { connectMac, newMac, type Socket } from "./helpers";
import { decrypt, receive, type TestSubscription } from "./mock-push";

const sub: TestSubscription = {
  publicKey: fromB64url(vectors.ua_public)!,
  privateKey: fromB64url(vectors.ua_private)!,
  auth: fromB64url(vectors.auth)!,
};
const ENDPOINT = "https://fcm.googleapis.com/fcm/send/test-subscription";

afterEach(() => vi.restoreAllMocks());

async function result(m: Socket) {
  for (;;) {
    const msg = await m.next();
    if (msg.t === "push_result") return msg;
  }
}

describe("push", () => {
  it("decrypts what the Mac's Rust code encrypted", async () => {
    expect(await decrypt(sub, fromB64url(vectors.body)!)).toBe(vectors.plaintext);
  });

  it("mock_push_receives_decryptable_body", async () => {
    const got: Promise<{ url: string; received: Awaited<ReturnType<typeof receive>> }>[] = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const request = new Request(input, init);
      got.push(receive(request, sub).then((received) => ({ url: request.url, received })));
      return new Response(null, { status: 201 });
    });
    const m = await connectMac(await newMac());
    m.send({ t: "push", id: "n-1", pair_id: "a", endpoint: ENDPOINT, ttl: 9999, urgency: "high", topic: "s1hash", body: vectors.body });
    expect(await result(m)).toMatchObject({ t: "push_result", id: "n-1", status: 201 });
    const { url, received } = await got[0]!;
    expect(url).toBe(ENDPOINT);
    expect(received.plaintext).toBe(vectors.plaintext);
    expect(received.claims.aud).toBe("https://fcm.googleapis.com");
    expect(received.claims.sub).toMatch(/^mailto:/);
    const now = Date.now() / 1000;
    expect(received.claims.exp).toBeGreaterThan(now);
    expect(received.claims.exp).toBeLessThanOrEqual(now + 24 * 3600);
    expect(received.headers).toMatchObject({ ttl: "600", urgency: "high", topic: "s1hash", "content-encoding": "aes128gcm" });
  });

  it("reports a gone subscription", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: 410 }));
    const m = await connectMac(await newMac());
    m.send({ t: "push", id: "n-2", pair_id: "a", endpoint: ENDPOINT, ttl: 60, body: vectors.body });
    expect(await result(m)).toMatchObject({ id: "n-2", status: 410 });
  });

  it("posts only to allow-listed push services", async () => {
    const fetch = vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: 201 }));
    const m = await connectMac(await newMac());
    for (const endpoint of ["https://evil.example/fcm", "http://fcm.googleapis.com/x", "https://fcm.googleapis.com.evil.example/x", "https://notify.windows.com/x", "https://fcm.googleapis.com:8443/x"]) {
      m.send({ t: "push", id: endpoint, pair_id: "a", endpoint, ttl: 60, body: vectors.body });
      expect(await result(m)).toMatchObject({ id: endpoint, status: 0, error: "endpoint_not_allowed" });
    }
    expect(fetch).not.toHaveBeenCalled();
    expect(allowedEndpoint("https://updates.push.services.mozilla.com/wpush/v2/x")).not.toBeNull();
    expect(allowedEndpoint("https://wns2-par02p.notify.windows.com/w/?token=x")).not.toBeNull();
    expect(allowedEndpoint("https://web.push.apple.com/x")).not.toBeNull();
  });

  it("refuses to post without a usable VAPID identity, and still answers", async () => {
    const fetch = vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: 201 }));
    const push = { endpoint: ENDPOINT, ttl: 60, body: vectors.body };
    expect(vapidReady({ ...env, VAPID_SUBJECT: undefined })).toBe(false);
    expect(await send({ ...env, VAPID_SUBJECT: undefined }, push)).toEqual({ status: 0, error: "no_vapid" });
    expect(await send({ ...env, VAPID_SUBJECT: "someone" }, push)).toEqual({ status: 0, error: "no_vapid" });
    expect(await send({ ...env, VAPID_PRIVATE: "AAAA" }, push)).toEqual({ status: 0, error: "no_vapid" });
    expect(fetch).not.toHaveBeenCalled();
  });

  it("serves the VAPID public key", async () => {
    const res = await SELF.fetch("https://relay.test/v1/vapid");
    expect(res.status).toBe(200);
    const { key } = (await res.json()) as { key: string };
    expect(fromB64url(key)).toHaveLength(65);
  });
});
