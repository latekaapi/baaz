// Who may connect: the Mac by signing a challenge (enrolling once with the
// owner's secret), a phone by a relay token the Mac put on the allow-list,
// a pairing phone by the slot token, once, before it expires.
import { describe, expect, it } from "vitest";
import pairing from "../../protocol/vectors/pairing.json";
import { fromB64url, macIdOf } from "../src/ids";
import { env, runInDurableObject } from "cloudflare:test";
import { allow, authFrame, connectMac, enrollHeaders, newMac, open, openSlot, randomToken, tokenHash, upgrade } from "./helpers";

const room = (macId: string) => env.MAC_ROOM.get(env.MAC_ROOM.idFromName(macId));

describe("mac auth", () => {
  it("derives the same mac id as the Mac", async () => {
    expect(await macIdOf(fromB64url(pairing.mac_pub)!)).toBe(pairing.mac_id);
  });

  it("enrolls with the secret, then reconnects without it", async () => {
    const mac = await newMac();
    const first = await connectMac(mac);
    first.ws.close(1000);
    const again = await connectMac(mac, undefined);
    again.ws.close(1000);
  });

  it("unenrolled_claim_403_and_nothing_stored", async () => {
    const mac = await newMac();
    expect((await upgrade(`/v1/m/${mac.id}/mac`)).status).toBe(403);
    expect((await upgrade(`/v1/m/${mac.id}/mac`, enrollHeaders("wrong"))).status).toBe(403);
    const stored = await runInDurableObject(room(mac.id), async (_, state) => (await state.storage.list()).size);
    expect(stored).toBe(0);
  });

  it("refuses a key whose id is not the mac id", async () => {
    const [mac, other] = [await newMac(), await newMac()];
    const s = await open(`/v1/m/${mac.id}/mac`, enrollHeaders());
    const { c } = await s.next();
    s.send(await authFrame({ ...other, id: mac.id }, c as string));
    expect((await s.closed).code).toBe(4401);
  });

  it("refuses another key once a Mac is bound, and a bad signature", async () => {
    const mac = await newMac();
    (await connectMac(mac)).ws.close(1000);
    const impostor = await newMac();
    const s = await open(`/v1/m/${mac.id}/mac`, enrollHeaders());
    const { c } = await s.next();
    s.send(await authFrame({ ...impostor, id: mac.id }, c as string));
    expect((await s.closed).code).toBe(4401);

    const t = await open(`/v1/m/${mac.id}/mac`);
    await t.next();
    // Signed over a different challenge.
    t.send(await authFrame(mac, "AAAA"));
    expect((await t.closed).code).toBe(4401);
  });

  it("closes a socket that speaks before authenticating", async () => {
    const mac = await newMac();
    const s = await open(`/v1/m/${mac.id}/mac`, enrollHeaders());
    await s.next();
    s.send({ t: "set_allow", version: 1, entries: [] });
    expect((await s.closed).code).toBe(4401);
  });

  it("keeps at most four sockets waiting to authenticate", async () => {
    const mac = await newMac();
    (await connectMac(mac)).ws.close(1000);
    const waiting = [];
    for (let i = 0; i < 5; i++) {
      const s = await open(`/v1/m/${mac.id}/mac`);
      await s.next();
      waiting.push(s);
    }
    expect((await waiting[0]!.closed).code).toBe(4401);
  });
});

describe("phone auth", () => {
  it("unauth_phone_rejected", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await allow(m, mac, 1, [{ pair_id: "pair-a", token }]);
    expect((await upgrade(`/v1/m/${mac.id}/phone/pair-a`)).status).toBe(401);
    expect((await upgrade(`/v1/m/${mac.id}/phone/pair-a`, { Authorization: `Bearer ${randomToken()}` })).status).toBe(401);
    expect((await upgrade(`/v1/m/${mac.id}/phone/pair-b`, { Authorization: `Bearer ${token}` })).status).toBe(401);
    const ok = await upgrade(`/v1/m/${mac.id}/phone/pair-a`, { Authorization: `Bearer ${token}` });
    expect(ok.status).toBe(101);
    ok.webSocket?.accept();
    ok.webSocket?.close(1000);
    // A browser socket carries the token as a subprotocol.
    const browser = await upgrade(`/v1/m/${mac.id}/phone/pair-a`, { "Sec-WebSocket-Protocol": `baaz-relay.1, bearer.${token}` });
    expect(browser.status).toBe(101);
    expect(browser.headers.get("Sec-WebSocket-Protocol")).toBe("baaz-relay.1");
    browser.webSocket?.accept();
    browser.webSocket?.close(1000);
  });

  it("refuses a Mac id with no Mac behind it", async () => {
    const mac = await newMac();
    expect((await upgrade(`/v1/m/${mac.id}/phone/pair-a`, { Authorization: `Bearer ${randomToken()}` })).status).toBe(401);
    expect((await upgrade("/v1/m/not-a-mac/mac")).status).toBe(404);
  });
});

describe("pairing slot", () => {
  it("slot_reused_rejected", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await openSlot(m, "slot-1", token, Date.now() + 60_000);
    expect((await upgrade(`/v1/m/${mac.id}/pair/slot-1`, { Authorization: `Bearer ${randomToken()}` })).status).toBe(401);
    const phone = await open(`/v1/m/${mac.id}/pair/slot-1`, { Authorization: `Bearer ${token}` });
    // The slot carries pairing messages both ways.
    phone.send("{\"t\":\"p1\"}");
    expect(await m.next()).toMatchObject({ t: "pair", slot: "slot-1", m: "{\"t\":\"p1\"}" });
    m.send({ t: "pair", slot: "slot-1", m: "{\"t\":\"p2\"}" });
    expect(await phone.next()).toMatchObject({ t: "p2" });
    expect((await upgrade(`/v1/m/${mac.id}/pair/slot-1`, { Authorization: `Bearer ${token}` })).status).toBe(410);
  });

  it("slot_expired_rejected", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await openSlot(m, "slot-2", token, Date.now() + 150);
    await new Promise((r) => setTimeout(r, 300));
    expect((await upgrade(`/v1/m/${mac.id}/pair/slot-2`, { Authorization: `Bearer ${token}` })).status).toBe(410);
    expect((await upgrade(`/v1/m/${mac.id}/pair/other`, { Authorization: `Bearer ${token}` })).status).toBe(410);
  });

  it("refuses a slot too far ahead or already past", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const hash = await tokenHash(randomToken());
    m.send({ t: "open_slot", slot_id: "slot-3", token_hash: hash, exp: Date.now() + 3_600_000 });
    expect(await m.next()).toMatchObject({ t: "relay_error", code: "bad_slot" });
    m.send({ t: "open_slot", slot_id: "slot-3", token_hash: hash, exp: Date.now() - 1 });
    expect(await m.next()).toMatchObject({ t: "relay_error", code: "bad_slot" });
  });

  it("a new slot replaces the open one; closing a slot ends its pairing socket", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const [first, second] = [randomToken(), randomToken()];
    await openSlot(m, "slot-a", first, Date.now() + 60_000);
    await openSlot(m, "slot-b", second, Date.now() + 60_000);
    expect((await upgrade(`/v1/m/${mac.id}/pair/slot-a`, { Authorization: `Bearer ${first}` })).status).toBe(410);
    const phone = await open(`/v1/m/${mac.id}/pair/slot-b`, { Authorization: `Bearer ${second}` });
    // Only the phone's own pairing messages go through.
    phone.send("{\"t\":\"set_allow\"}");
    phone.send("{\"t\":\"p1\"}");
    expect(await m.next()).toMatchObject({ t: "pair", m: "{\"t\":\"p1\"}" });
    // A newer slot ends the pairing in progress; so does closing the slot.
    const third = randomToken();
    await openSlot(m, "slot-c", third, Date.now() + 60_000);
    expect((await phone.closed).code).toBe(1000);
    const again = await open(`/v1/m/${mac.id}/pair/slot-c`, { Authorization: `Bearer ${third}` });
    m.send({ t: "close_slot" });
    expect((await again.closed).code).toBe(1000);
    expect((await upgrade(`/v1/m/${mac.id}/pair/slot-b`, { Authorization: `Bearer ${second}` })).status).toBe(410);
  });
});
