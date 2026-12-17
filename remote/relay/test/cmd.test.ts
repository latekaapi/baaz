// POST /cmd: the service worker's notification action. One sealed frame
// in for the phone's own pairing, the Mac's sealed reply out.
import { SELF } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { allow, connectMac, newMac, randomToken, sealedFrame, type Socket } from "./helpers";

const post = (macId: string, pair: string, token: string | null, body: string) =>
  SELF.fetch(`https://relay.test/v1/m/${macId}/phone/${pair}/cmd`, {
    method: "POST",
    headers: token ? { Authorization: `Bearer ${token}` } : {},
    body,
  });

async function nextOf(m: Socket, t: string) {
  for (;;) {
    const msg = await m.next();
    if (msg.t === t) return msg;
  }
}

describe("POST /cmd", () => {
  it("relays one sealed frame and returns the Mac's reply", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await allow(m, mac, 1, [{ pair_id: "a", token }]);
    const response = post(mac.id, "a", token, sealedFrame("a", "decide"));
    const asked = await nextOf(m, "cmd_http");
    expect(asked).toMatchObject({ pair_id: "a", frame: sealedFrame("a", "decide") });
    m.send({ t: "cmd_http_reply", req: asked.req, frame: sealedFrame("a", "ack") });
    const res = await response;
    expect(res.status).toBe(200);
    expect(await res.text()).toBe(sealedFrame("a", "ack"));
  });

  it("answers the browser's CORS check, and labels its answers", async () => {
    const mac = await newMac();
    const pre = await SELF.fetch(`https://relay.test/v1/m/${mac.id}/phone/a/cmd`, {
      method: "OPTIONS",
      headers: { Origin: "https://app.test", "Access-Control-Request-Method": "POST", "Access-Control-Request-Headers": "authorization, content-type" },
    });
    expect(pre.status).toBe(204);
    expect(pre.headers.get("Access-Control-Allow-Origin")).toBe("*");
    expect(pre.headers.get("Access-Control-Allow-Headers")).toContain("Authorization");
    const refused = await post(mac.id, "a", null, sealedFrame("a", "x"));
    expect(refused.status).toBe(401);
    expect(refused.headers.get("Access-Control-Allow-Origin")).toBe("*");
    expect((await SELF.fetch("https://relay.test/v1/vapid")).headers.get("Access-Control-Allow-Origin")).toBe("*");
    // /v1/vapid answers GET only, and never wakes a room.
    const posted = await SELF.fetch("https://relay.test/v1/vapid", { method: "POST" });
    expect(posted.status).toBe(405);
    // The sockets' routes are not opened to other origins.
    const other = await SELF.fetch(`https://relay.test/v1/m/${mac.id}/mac`, { method: "OPTIONS" });
    expect(other.headers.get("Access-Control-Allow-Origin")).toBeNull();
  });

  it("refuses a missing bearer, another pairing's frame, and says when the Mac is away or silent", async () => {
    const mac = await newMac();
    const m = await connectMac(mac);
    const token = randomToken();
    await allow(m, mac, 1, [{ pair_id: "a", token }]);
    expect((await post(mac.id, "a", null, sealedFrame("a", "x"))).status).toBe(401);
    expect((await post(mac.id, "a", token, sealedFrame("b", "x"))).status).toBe(400);
    const silent = await post(mac.id, "a", token, sealedFrame("a", "x"));
    expect(silent.status).toBe(504);
    m.ws.close(1000);
    await m.closed;
    const away = await post(mac.id, "a", token, sealedFrame("a", "x"));
    expect(away.status).toBe(409);
    expect(await away.json()).toEqual({ error: "mac_offline" });
  });
});
