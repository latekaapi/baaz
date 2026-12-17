// The allow-list only moves forward and is the Mac's own; removing a phone
// closes it; every socket is bounded in frame size and rate; frames for an
// absent side wait a bounded time; a newer socket replaces an older one.
import { env, runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { describe, expect, it, vi } from "vitest";
import { allow, connectMac, newMac, open, randomToken, sealedFrame, signAllow, upgrade, type Socket } from "./helpers";

const bearer = (token: string) => ({ Authorization: `Bearer ${token}` });

async function room(macId: string) {
  return env.MAC_ROOM.get(env.MAC_ROOM.idFromName(macId));
}

/** Makes every stored queue or hold entry look `age` ms old. */
async function age(macId: string, prefix: string, ms: number): Promise<void> {
  await runInDurableObject(await room(macId), async (_, state) => {
    const entries = await state.storage.list<{ at: number }>({ prefix });
    for (const [key, value] of entries) await state.storage.put(key, { ...value, at: value.at - ms });
  });
}

async function barrier(mac: Socket): Promise<void> {
  mac.send({ t: "ping" });
  for (;;) if ((await mac.next()).t === "pong") return;
}

describe("allow-list", () => {
  it("allow_list_only_moves_forward_and_is_signed", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    await allow(m, mac, 2, [{ pair_id: "a", token: randomToken() }]);
    m.send(await signAllow(mac, 2, []));
    expect(await m.next()).toMatchObject({ t: "relay_error", code: "stale_allow" });
    m.send(await signAllow(mac, 1, []));
    expect(await m.next()).toMatchObject({ t: "relay_error", code: "stale_allow" });
    const forged = await signAllow(mac, 3, []);
    m.send({ ...forged, version: 4 });
    expect(await m.next()).toMatchObject({ t: "relay_error", code: "bad_allow" });
    const tooMany = Array.from({ length: 17 }, (_, i) => ({ pair_id: `p${i}`, token: randomToken() }));
    m.send(await signAllow(mac, 5, tooMany));
    expect(await m.next()).toMatchObject({ t: "relay_error", code: "bad_allow" });
  });

  it("revoked_phone_closed_4401", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const [a, b] = [randomToken(), randomToken()];
    await allow(m, mac, 1, [{ pair_id: "a", token: a }, { pair_id: "b", token: b }]);
    const phoneA = await open(`/v1/m/${mac.id}/phone/a`, bearer(a));
    const phoneB = await open(`/v1/m/${mac.id}/phone/b`, bearer(b));
    await allow(m, mac, 2, [{ pair_id: "b", token: b }]);
    expect((await phoneA.closed).code).toBe(4401);
    // B stays: it still hears the Mac.
    m.send(sealedFrame("b", "after"));
    expect((await nextSealed(phoneB)).raw).toBe(sealedFrame("b", "after"));
    // A's bearer is refused from now on, and nothing is queued for it.
    expect((await upgrade(`/v1/m/${mac.id}/phone/a`, bearer(a))).status).toBe(401);
    m.send(sealedFrame("a", "for the removed phone"));
    await barrier(m);
    const queued = await runInDurableObject(await room(mac.id), async (_, state) => (await state.storage.list({ prefix: "q:a:" })).size);
    expect(queued).toBe(0);
  });

  it("revocation drops what was already queued for the phone", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const [a, b] = [randomToken(), randomToken()];
    await allow(m, mac, 1, [{ pair_id: "a", token: a }, { pair_id: "b", token: b }]);
    m.send(sealedFrame("a", "waiting"));
    await barrier(m);
    await allow(m, mac, 2, [{ pair_id: "b", token: b }]);
    const queued = await runInDurableObject(await room(mac.id), async (_, state) => (await state.storage.list({ prefix: "q:a:" })).size);
    expect(queued).toBe(0);
  });
});

async function nextSealed(s: Socket) {
  for (;;) {
    const msg = await s.next();
    if (typeof msg.s === "string") return msg;
  }
}

describe("limits", () => {
  it("frame_too_large_closes_1009", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    m.send(sealedFrame("a", "x".repeat(128 * 1024)));
    expect((await m.closed).code).toBe(1009);
  });

  it("rate_limit_closes_4429", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    for (let i = 0; i < 260; i++) m.send({ t: "ping" });
    expect((await m.closed).code).toBe(4429);
  });

  it("queue_keeps_the_newest_64_frames_for_an_absent_phone", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await allow(m, mac, 1, [{ pair_id: "a", token }]);
    for (let i = 0; i < 70; i++) m.send(sealedFrame("a", `f${i}`));
    await barrier(m);
    const phone = await open(`/v1/m/${mac.id}/phone/a`, bearer(token));
    for (let i = 6; i < 70; i++) expect((await nextSealed(phone)).raw).toBe(sealedFrame("a", `f${i}`));
  });

  it("queue_holds_at_most_1_mib_per_pair", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await allow(m, mac, 1, [{ pair_id: "a", token }]);
    const big = "y".repeat(120 * 1024);
    for (let i = 0; i < 10; i++) m.send(sealedFrame("a", `${i}${big}`));
    await barrier(m);
    const held = await runInDurableObject(await room(mac.id), async (_, state) => [...(await state.storage.list<{ frame: string }>({ prefix: "q:a:" })).values()]);
    const bytes = held.reduce((n, h) => n + h.frame.length, 0);
    expect(bytes).toBeLessThanOrEqual(1024 * 1024);
    expect(held.length).toBe(8);
    expect(held.at(-1)!.frame).toBe(sealedFrame("a", `9${big}`));
  });

  it("queue_drops_frames_older_than_10_minutes", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await allow(m, mac, 1, [{ pair_id: "a", token }]);
    m.send(sealedFrame("a", "old"));
    await barrier(m);
    await age(mac.id, "q:a:", 10 * 60_000 + 1);
    m.send(sealedFrame("a", "new"));
    await barrier(m);
    const phone = await open(`/v1/m/${mac.id}/phone/a`, bearer(token));
    expect((await nextSealed(phone)).raw).toBe(sealedFrame("a", "new"));
  });

  it("phone_frames_wait_for_the_mac_then_say_mac_offline", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await allow(m, mac, 1, [{ pair_id: "a", token }]);
    m.ws.close(1000);
    await m.closed;
    const phone = await open(`/v1/m/${mac.id}/phone/a`, bearer(token));
    expect(await phone.next()).toMatchObject({ t: "presence", mac_online: false });
    phone.send(sealedFrame("a", "held"));
    phone.send(sealedFrame("b", "not mine"));
    // The Mac comes back within the minute: it gets the frame.
    const back = await connectMac(mac);
    expect((await nextSealed(back)).raw).toBe(sealedFrame("a", "held"));
    expect(await phone.next()).toMatchObject({ t: "presence", mac_online: true });
    back.ws.close(1000);
    await back.closed;
    expect(await phone.next()).toMatchObject({ t: "presence", mac_online: false });
    // It does not: after 60 s the phone hears mac_offline.
    phone.send(sealedFrame("a", "late"));
    await new Promise((r) => setTimeout(r, 20));
    await age(mac.id, "h:a:", 60_001);
    expect(await runDurableObjectAlarm(await room(mac.id))).toBe(true);
    expect(await phone.next()).toMatchObject({ t: "mac_offline" });
  });

  it("held_frames_are_capped_per_pair", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await allow(m, mac, 1, [{ pair_id: "a", token }]);
    m.ws.close(1000);
    await m.closed;
    const phone = await open(`/v1/m/${mac.id}/phone/a`, bearer(token));
    await phone.next();
    const big = "z".repeat(120 * 1024);
    for (let i = 0; i < 12; i++) phone.send(sealedFrame("a", `${i}${big}`));
    for (let i = 0; i < 70; i++) phone.send(sealedFrame("a", `small${i}`));
    // Until the room has taken the last frame (82 frames, 1.4 MiB, may take a while under load).
    const read = async () => runInDurableObject(await room(mac.id), async (_, state) => [...(await state.storage.list<{ frame: string }>({ prefix: "h:a:" })).values()]);
    const last = sealedFrame("a", "small69");
    const held = await vi.waitFor(async () => {
      const now = await read();
      if (now.at(-1)?.frame !== last) throw new Error("still arriving");
      return now;
    }, { timeout: 5000, interval: 50 });
    expect(held.length).toBeLessThanOrEqual(64);
    expect(held.reduce((n, h) => n + h.frame.length, 0)).toBeLessThanOrEqual(1024 * 1024);
    expect(held.at(-1)!.frame).toBe(sealedFrame("a", "small69"));
  });

  it("the alarm sweeps expired queued frames", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await allow(m, mac, 1, [{ pair_id: "a", token }]);
    m.send(sealedFrame("a", "stale"));
    await barrier(m);
    await age(mac.id, "q:a:", 10 * 60_000 + 1);
    expect(await runDurableObjectAlarm(await room(mac.id))).toBe(true);
    const left = await runInDurableObject(await room(mac.id), async (_, state) => (await state.storage.list({ prefix: "q:" })).size);
    expect(left).toBe(0);
  });

  it("newer_socket_replaces_older_4409", async () => {
    const mac = await newMac();
    const first = await connectMac(mac);
    const second = await connectMac(mac);
    expect((await first.closed).code).toBe(4409);
    const token = randomToken();
    await allow(second, mac, 1, [{ pair_id: "a", token }]);
    const p1 = await open(`/v1/m/${mac.id}/phone/a`, bearer(token));
    await open(`/v1/m/${mac.id}/phone/a`, bearer(token));
    expect((await p1.closed).code).toBe(4409);
  });
});
