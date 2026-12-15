// The phone subscribes once notifications are allowed, with the relay's
// VAPID key, and hands the Mac the subscription's endpoint and keys.
import { describe, expect, it } from "vitest";
import { pushSubscription, type PushEnv } from "../src/pushsub";

const bytes = (n: number, fill: number) => new Uint8Array(n).fill(fill).buffer;

function env(permission: NotificationPermission, existing: boolean) {
  const subscribed: BufferSource[] = [];
  const fetched: string[] = [];
  const sub = { endpoint: "https://fcm.googleapis.com/fcm/send/x", getKey: (k: "p256dh" | "auth") => (k === "p256dh" ? bytes(65, 4) : bytes(16, 9)) };
  const e: PushEnv = {
    permission: () => permission,
    manager: async () => ({
      getSubscription: async () => (existing ? sub : null),
      subscribe: async (o) => (subscribed.push(o.applicationServerKey), sub),
    }),
    fetch: (async (url: string) => (fetched.push(url), Response.json({ key: "BAAA" }))) as unknown as typeof fetch,
  };
  return { e, subscribed, fetched };
}

describe("push subscription", () => {
  it("subscribes with the relay's VAPID key and gives the keys as base64url", async () => {
    const { e, subscribed, fetched } = env("granted", false);
    const got = await pushSubscription("wss://relay.test", e);
    expect(fetched).toEqual(["https://relay.test/v1/vapid"]);
    expect(subscribed).toHaveLength(1);
    expect(got).toEqual({ endpoint: "https://fcm.googleapis.com/fcm/send/x", p256dh: "BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ", auth: "CQkJCQkJCQkJCQkJCQkJCQ" });
  });

  it("reuses a subscription, and does nothing until notifications are allowed", async () => {
    const reuse = env("granted", true);
    expect((await pushSubscription("ws://127.0.0.1:8788", reuse.e))?.endpoint).toBe("https://fcm.googleapis.com/fcm/send/x");
    expect(reuse.fetched).toEqual([]);
    for (const p of ["default", "denied"] as const) expect(await pushSubscription("wss://relay.test", env(p, false).e)).toBeNull();
  });
});
