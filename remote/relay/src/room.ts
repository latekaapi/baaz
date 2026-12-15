// One Mac's room: its sockets, allow-list and pairing slot. Built on the
// hibernation API: every socket's role and auth live in its attachment, so
// the object can be evicted between messages and pick up where it left off.
// Sealed frames are routed by the pair id in their clear header and never
// opened; logs carry ids, sizes and close codes only.
import { DurableObject } from "cloudflare:workers";
import type { Env } from "./index";
import { b64url, fromB64url, macIdOf, MAC_ID, PAIR_ID, sameHash, tokenHash } from "./ids";

/** What a socket is, kept across hibernation. */
type Attachment =
  | { role: "mac"; mac_id: string; authed: boolean; challenge: string }
  | { role: "phone"; pair_id: string }
  | { role: "pair"; slot_id: string };

interface AllowList {
  version: number;
  entries: Record<string, string>;
}

interface Slot {
  slot_id: string;
  token_hash: string;
  exp: number;
}

export const CLOSE_AUTH = 4401;
export const SLOT_MAX_AHEAD_MS = 10 * 60_000;
export const MAX_PAIRINGS = 16;
const PROTOCOL = "baaz-relay.1";

type Json = Record<string, unknown>;

function parse(text: string): Json | null {
  try {
    const v: unknown = JSON.parse(text);
    return typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Json) : null;
  } catch {
    return null;
  }
}

/** The pair id in a sealed frame's clear header, if it has one. */
export function sealedPair(frame: Json): string | null {
  if (typeof frame.s !== "string") return null;
  const hdr = fromB64url(frame.s.split(".")[0] ?? "");
  if (!hdr) return null;
  const header = parse(new TextDecoder().decode(hdr));
  return typeof header?.p === "string" ? header.p : null;
}

/** A bearer token from the Authorization header or a `bearer.` subprotocol. */
function bearer(request: Request): { token: string | null; subprotocol: boolean } {
  const auth = request.headers.get("Authorization");
  if (auth?.startsWith("Bearer ")) return { token: auth.slice(7).trim(), subprotocol: false };
  const offered = (request.headers.get("Sec-WebSocket-Protocol") ?? "").split(",").map((p) => p.trim());
  const token = offered.find((p) => p.startsWith("bearer."))?.slice(7) ?? null;
  return { token, subprotocol: token !== null };
}

export class MacRoom extends DurableObject<Env> {
  async fetch(request: Request): Promise<Response> {
    const parts = new URL(request.url).pathname.split("/");
    const [, , , macId, kind, id, extra] = parts;
    if (!macId || !MAC_ID.test(macId)) return new Response("not found", { status: 404 });
    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return new Response("expected a websocket", { status: 426 });
    }
    if (kind === "mac" && id === undefined) return this.acceptMac(macId);
    if (kind === "phone" && id && PAIR_ID.test(id) && extra === undefined) return this.acceptPhone(request, id);
    if (kind === "pair" && id && PAIR_ID.test(id) && extra === undefined) return this.acceptPair(request, id);
    return new Response("not found", { status: 404 });
  }

  private accept(attachment: Attachment, tags: string[], subprotocol = false): Response {
    const [client, server] = Object.values(new WebSocketPair()) as [WebSocket, WebSocket];
    this.ctx.acceptWebSocket(server, tags);
    server.serializeAttachment(attachment);
    const headers = subprotocol ? { "Sec-WebSocket-Protocol": PROTOCOL } : undefined;
    if (attachment.role === "mac") server.send(JSON.stringify({ t: "challenge", c: attachment.challenge }));
    return new Response(null, { status: 101, webSocket: client, headers });
  }

  private acceptMac(macId: string): Response {
    const challenge = b64url(crypto.getRandomValues(new Uint8Array(32)));
    return this.accept({ role: "mac", mac_id: macId, authed: false, challenge }, ["mac"]);
  }

  private async acceptPhone(request: Request, pairId: string): Promise<Response> {
    const { token, subprotocol } = bearer(request);
    const allow = await this.ctx.storage.get<AllowList>("allow");
    const want = allow?.entries[pairId];
    if (!token || !want || !sameHash(await tokenHash(token), want)) {
      return new Response("unauthorized", { status: 401 });
    }
    return this.accept({ role: "phone", pair_id: pairId }, ["phone", `pair:${pairId}`], subprotocol);
  }

  private async acceptPair(request: Request, slotId: string): Promise<Response> {
    const { token, subprotocol } = bearer(request);
    const slot = await this.ctx.storage.get<Slot>("slot");
    if (!slot || slot.slot_id !== slotId || slot.exp <= Date.now()) {
      return new Response("gone", { status: 410 });
    }
    // A wrong token does not use the slot up.
    if (!token || !sameHash(await tokenHash(token), slot.token_hash)) {
      return new Response("unauthorized", { status: 401 });
    }
    await this.ctx.storage.delete("slot");
    return this.accept({ role: "pair", slot_id: slotId }, ["pair", `slot:${slotId}`], subprotocol);
  }

  private mac(): WebSocket | undefined {
    return this.ctx.getWebSockets("mac").find((ws) => (ws.deserializeAttachment() as Attachment & { authed?: boolean }).authed);
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    const text = typeof message === "string" ? message : new TextDecoder().decode(message);
    const at = ws.deserializeAttachment() as Attachment;
    switch (at.role) {
      case "mac":
        if (!at.authed) return this.authenticate(ws, at, text);
        return this.fromMac(ws, text);
      case "phone":
        return this.fromPhone(at, text);
      case "pair":
        this.mac()?.send(JSON.stringify({ t: "pair", slot: at.slot_id, m: text }));
        return;
    }
  }

  private async authenticate(ws: WebSocket, at: Extract<Attachment, { role: "mac" }>, text: string): Promise<void> {
    const msg = parse(text);
    const pub = typeof msg?.mac_pub === "string" ? fromB64url(msg.mac_pub) : null;
    const sig = typeof msg?.sig === "string" ? fromB64url(msg.sig) : null;
    const refuse = () => ws.close(CLOSE_AUTH, "unauthorized");
    if (msg?.t !== "auth" || !pub || !sig || pub.length !== 32) return refuse();
    const bound = await this.ctx.storage.get<string>("mac_pub");
    if (bound !== undefined) {
      if (bound !== b64url(pub)) return refuse();
    } else {
      const enroll = typeof msg.enroll === "string" ? msg.enroll : "";
      const secret = this.env.RELAY_ENROLL_SECRET ?? "";
      if (!secret || !sameHash(await tokenHash(enroll), await tokenHash(secret))) return refuse();
      if ((await macIdOf(pub)) !== at.mac_id) return refuse();
    }
    const signed = new Uint8Array([...new TextEncoder().encode(`baaz-relay/1${at.mac_id}`), ...fromB64url(at.challenge)!]);
    let valid = false;
    try {
      const key = await crypto.subtle.importKey("raw", pub, { name: "Ed25519" }, false, ["verify"]);
      valid = await crypto.subtle.verify("Ed25519", key, sig, signed);
    } catch {
      valid = false;
    }
    if (!valid) return refuse();
    if (bound === undefined) await this.ctx.storage.put("mac_pub", b64url(pub));
    ws.serializeAttachment({ ...at, authed: true, challenge: "" });
    ws.send(JSON.stringify({ t: "authed" }));
  }

  private async fromMac(ws: WebSocket, text: string): Promise<void> {
    const msg = parse(text);
    if (!msg) return;
    if (typeof msg.s === "string") {
      const pairId = sealedPair(msg);
      if (pairId) for (const phone of this.ctx.getWebSockets(`pair:${pairId}`)) phone.send(text);
      return;
    }
    const error = (code: string) => ws.send(JSON.stringify({ t: "relay_error", code }));
    switch (msg.t) {
      case "ping":
        ws.send(JSON.stringify({ t: "pong" }));
        return;
      case "open_slot": {
        const { slot_id, token_hash, exp } = msg;
        const now = Date.now();
        if (typeof slot_id !== "string" || !PAIR_ID.test(slot_id) || typeof token_hash !== "string" || !/^[0-9a-f]{64}$/.test(token_hash)
          || typeof exp !== "number" || exp <= now || exp > now + SLOT_MAX_AHEAD_MS) {
          return error("bad_slot");
        }
        await this.ctx.storage.put<Slot>("slot", { slot_id, token_hash, exp });
        return;
      }
      case "close_slot":
        await this.ctx.storage.delete("slot");
        return;
      case "set_allow": {
        const { version, entries } = msg;
        if (typeof version !== "number" || !Array.isArray(entries) || entries.length > MAX_PAIRINGS) return error("bad_allow");
        const list: Record<string, string> = {};
        for (const e of entries as Json[]) {
          if (typeof e?.pair_id !== "string" || !PAIR_ID.test(e.pair_id) || typeof e.token_hash !== "string" || !/^[0-9a-f]{64}$/.test(e.token_hash)) {
            return error("bad_allow");
          }
          list[e.pair_id] = e.token_hash;
        }
        await this.ctx.storage.put<AllowList>("allow", { version, entries: list });
        return;
      }
      case "pair": {
        if (typeof msg.slot !== "string" || typeof msg.m !== "string") return error("bad_pair");
        for (const phone of this.ctx.getWebSockets(`slot:${msg.slot}`)) phone.send(msg.m);
        return;
      }
      default:
        return error("unknown");
    }
  }

  private fromPhone(at: Extract<Attachment, { role: "phone" }>, text: string): void {
    const msg = parse(text);
    // A phone speaks only sealed frames for its own pairing.
    if (!msg || sealedPair(msg) !== at.pair_id) return;
    this.mac()?.send(text);
  }

  async webSocketClose(ws: WebSocket, code: number): Promise<void> {
    const at = ws.deserializeAttachment() as Attachment;
    if (at.role === "pair") this.mac()?.send(JSON.stringify({ t: "pair_closed", slot: at.slot_id }));
    try {
      ws.close(code === 1005 || code === 1006 ? 1000 : code, "closed");
    } catch {
      // Already closed.
    }
  }
}
