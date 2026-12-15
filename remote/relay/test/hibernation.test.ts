// The room can be evicted between any two messages (the hibernation API):
// auth, roles and routing must come back from attachments and storage.
import { env, evictDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { allow, authFrame, connectMac, ENROLL, newMac, open, openSlot, randomToken, sealedFrame, type Socket } from "./helpers";

const bearer = (token: string) => ({ Authorization: `Bearer ${token}` });
const stub = (macId: string) => env.MAC_ROOM.get(env.MAC_ROOM.idFromName(macId));
const hibernate = (macId: string) => evictDurableObject(stub(macId), { webSockets: "hibernate" });

async function nextSealed(s: Socket) {
  for (;;) {
    const msg = await s.next();
    if (typeof msg.s === "string") return msg;
  }
}

describe("hibernation", () => {
  it("survives_hibernation", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await allow(m, mac, 1, [{ pair_id: "a", token }]);
    const phone = await open(`/v1/m/${mac.id}/phone/a`, bearer(token));
    expect(await phone.next()).toMatchObject({ t: "presence", online: true });

    await hibernate(mac.id);
    phone.send(sealedFrame("a", "to-mac"));
    expect((await nextSealed(m)).raw).toBe(sealedFrame("a", "to-mac"));

    await hibernate(mac.id);
    m.send(sealedFrame("a", "to-phone"));
    expect((await nextSealed(phone)).raw).toBe(sealedFrame("a", "to-phone"));

    // A frame claiming another pairing is still refused after waking.
    await hibernate(mac.id);
    phone.send(sealedFrame("b", "spoof"));
    phone.send(sealedFrame("a", "real"));
    expect((await nextSealed(m)).raw).toBe(sealedFrame("a", "real"));

    // The allow-list version survives too.
    await hibernate(mac.id);
    await allow(m, mac, 2, [{ pair_id: "a", token }]);
  });

  it("a mac half-way through auth finishes after waking", async () => {
    const mac = await newMac();
    const s = await open(`/v1/m/${mac.id}/mac`);
    const { c } = await s.next();
    await hibernate(mac.id);
    s.send(await authFrame(mac, c as string, ENROLL));
    expect(await s.next()).toMatchObject({ t: "authed" });
  });

  it("a pairing socket keeps routing after waking", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await openSlot(m, "slot-h", token, Date.now() + 60_000);
    const phone = await open(`/v1/m/${mac.id}/pair/slot-h`, bearer(token));
    await hibernate(mac.id);
    phone.send("{\"t\":\"p1\"}");
    expect(await m.next()).toMatchObject({ t: "pair", slot: "slot-h" });
    await hibernate(mac.id);
    m.send({ t: "pair", slot: "slot-h", m: "{\"t\":\"p2\"}" });
    expect(await phone.next()).toMatchObject({ t: "p2" });
  });

  it("answers a bare ping without waking the room", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    await hibernate(mac.id);
    m.ws.send("ping");
    const reply = await new Promise<string>((r) => m.ws.addEventListener("message", (e) => r(e.data as string), { once: true }));
    expect(reply).toBe("pong");
  });
});
