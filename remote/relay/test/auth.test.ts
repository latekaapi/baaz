// Who may connect: the Mac by signing a challenge (enrolling once with the
// owner's secret), a phone by a relay token the Mac put on the allow-list,
// a pairing phone by the slot token, once, before it expires.
import { describe, expect, it } from "vitest";
import pairing from "../../protocol/vectors/pairing.json";
import { fromB64url, macIdOf } from "../src/ids";
import { allow, authFrame, connectMac, ENROLL, newMac, open, openSlot, randomToken, upgrade } from "./helpers";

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

  it("refuses a first claim without the enrollment secret", async () => {
    const mac = await newMac();
    const s = await open(`/v1/m/${mac.id}/mac`);
    const { c } = await s.next();
    s.send(await authFrame(mac, c as string, "wrong"));
    expect((await s.closed).code).toBe(4401);
  });

  it("refuses a key whose id is not the mac id", async () => {
    const [mac, other] = [await newMac(), await newMac()];
    const s = await open(`/v1/m/${mac.id}/mac`);
    const { c } = await s.next();
    s.send(await authFrame({ ...other, id: mac.id }, c as string, ENROLL));
    expect((await s.closed).code).toBe(4401);
  });

  it("refuses another key once a Mac is bound, and a bad signature", async () => {
    const mac = await newMac();
    (await connectMac(mac)).ws.close(1000);
    const impostor = await newMac();
    const s = await open(`/v1/m/${mac.id}/mac`);
    const { c } = await s.next();
    s.send(await authFrame({ ...impostor, id: mac.id }, c as string, ENROLL));
    expect((await s.closed).code).toBe(4401);

    const t = await open(`/v1/m/${mac.id}/mac`);
    await t.next();
    // Signed over a different challenge.
    t.send(await authFrame(mac, "AAAA", ENROLL));
    expect((await t.closed).code).toBe(4401);
  });

  it("closes a socket that speaks before authenticating", async () => {
    const mac = await newMac();
    const s = await open(`/v1/m/${mac.id}/mac`);
    await s.next();
    s.send({ t: "set_allow", version: 1, entries: [] });
    expect((await s.closed).code).toBe(4401);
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

  it("refuses a slot too far ahead and closes one on request", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    m.send({ t: "open_slot", slot_id: "slot-3", token_hash: "00", exp: Date.now() + 3_600_000 });
    expect(await m.next()).toMatchObject({ t: "relay_error", code: "bad_slot" });
    await openSlot(m, "slot-4", token, Date.now() + 60_000);
    m.send({ t: "close_slot" });
    m.send({ t: "ping" });
    await m.next();
    expect((await upgrade(`/v1/m/${mac.id}/pair/slot-4`, { Authorization: `Bearer ${token}` })).status).toBe(410);
  });
});
