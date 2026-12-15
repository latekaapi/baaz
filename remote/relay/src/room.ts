// One Mac's room: its sockets, allow-list and pairing slot. Built on the
// hibernation API: every socket's role and auth live in its attachment and
// everything kept between messages is in storage, so the object can be
// evicted between messages and pick up where it left off. Sealed frames are
// routed by the pair id in their clear header and never opened; logs carry
// ids, sizes and close codes only.
import { DurableObject } from "cloudflare:workers";
import type { Env } from "./index";
import { readPush, send as sendPush } from "./push";
import { allowMessage, b64url, fromB64url, macIdOf, MAC_ID, PAIR_ID, sameHash, tokenHash } from "./ids";

/** What a socket is, kept across hibernation. */
type Attachment =
  | { role: "mac"; mac_id: string; authed: boolean; challenge: string; opened: number; enrolled: boolean }
  | { role: "phone"; pair_id: string }
  | { role: "pair"; slot_id: string; exp: number };

interface AllowList {
  version: number;
  entries: Record<string, string>;
}

interface Slot {
  slot_id: string;
  token_hash: string;
  exp: number;
}

/** A frame waiting for its reader. */
interface Waiting {
  at: number;
  frame: string;
  pair?: string;
}

export const CLOSE_AUTH = 4401;
export const CLOSE_REPLACED = 4409;
export const CLOSE_RATE = 4429;
export const CLOSE_TOO_BIG = 1009;
export const FRAME_MAX = 128 * 1024;
export const PAIR_FRAME_MAX = 8 * 1024;
export const RATE_PER_SEC = 50;
export const RATE_BURST = 200;
export const SLOT_MAX_AHEAD_MS = 10 * 60_000;
export const MAX_PAIRINGS = 16;
export const QUEUE_FRAMES = 64;
export const QUEUE_BYTES = 1024 * 1024;
export const QUEUE_TTL_MS = 10 * 60_000;
export const HOLD_MS = 60_000;
export const AUTH_DEADLINE_MS = 10_000;
export const MAX_UNAUTHED_MACS = 4;
export const CMD_TIMEOUT_MS = 10_000;
export const ENROLL_HEADER = "X-Baaz-Enroll";
const PROTOCOL = "baaz-relay.1";
const HASH = /^[0-9a-f]{64}$/;
/** What a pairing phone may send: its own pairing messages only. */
const PHONE_PAIR_MSGS = new Set(["p1", "p3", "p4"]);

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
  return typeof header?.p === "string" && PAIR_ID.test(header.p) ? header.p : null;
}

/** A bearer token from the Authorization header or a `bearer.` subprotocol. */
function bearer(request: Request): { token: string | null; subprotocol: boolean } {
  const auth = request.headers.get("Authorization");
  if (auth?.startsWith("Bearer ")) return { token: auth.slice(7).trim(), subprotocol: false };
  const offered = (request.headers.get("Sec-WebSocket-Protocol") ?? "").split(",").map((p) => p.trim());
  const token = offered.find((p) => p.startsWith("bearer."))?.slice(7) ?? null;
  return { token, subprotocol: token !== null };
}

/** Storage keys sort in arrival order within a prefix: time, then a counter. */
function seqKey(prefix: string, n: number): string {
  return `${prefix}${Date.now().toString().padStart(15, "0")}:${n.toString().padStart(9, "0")}`;
}

/** A token bucket per socket. In memory: after an eviction the bucket is full again. */
class Bucket {
  private tokens = RATE_BURST;
  private last = Date.now();
  take(): boolean {
    const now = Date.now();
    this.tokens = Math.min(RATE_BURST, this.tokens + ((now - this.last) / 1000) * RATE_PER_SEC);
    this.last = now;
    if (this.tokens < 1) return false;
    this.tokens -= 1;
    return true;
  }
}

export class MacRoom extends DurableObject<Env> {
  private buckets = new WeakMap<WebSocket, Bucket>();
  private counter = 0;
  /** POST /cmd requests waiting for the Mac's reply. In memory: the room stays awake while one is open. */
  private pending = new Map<string, (frame: string) => void>();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    // Keep-alives are answered by the runtime without waking the room.
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  async fetch(request: Request): Promise<Response> {
    const parts = new URL(request.url).pathname.split("/");
    const [, , , macId, kind, id, extra] = parts;
    if (!macId || !MAC_ID.test(macId)) return new Response("not found", { status: 404 });
    if (kind === "phone" && id && PAIR_ID.test(id) && extra === "cmd" && parts.length === 7) {
      return request.method === "POST" ? this.httpCommand(request, id) : new Response("method not allowed", { status: 405 });
    }
    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return new Response("expected a websocket", { status: 426 });
    }
    if (kind === "mac" && id === undefined) return this.acceptMac(request, macId);
    if (kind === "phone" && id && PAIR_ID.test(id) && extra === undefined) return this.acceptPhone(request, id);
    if (kind === "pair" && id && PAIR_ID.test(id) && extra === undefined) return this.acceptPair(request, id);
    return new Response("not found", { status: 404 });
  }

  private accept(attachment: Attachment, tags: string[], subprotocol = false): { response: Response; server: WebSocket } {
    const [client, server] = Object.values(new WebSocketPair()) as [WebSocket, WebSocket];
    this.ctx.acceptWebSocket(server, tags);
    server.serializeAttachment(attachment);
    const headers = subprotocol ? { "Sec-WebSocket-Protocol": PROTOCOL } : undefined;
    return { response: new Response(null, { status: 101, webSocket: client, headers }), server };
  }

  /**
   * A Mac socket. A Mac id nobody has claimed yet needs the owner's
   * enrollment secret on the upgrade itself (403 otherwise, and nothing is
   * stored), so strangers cannot mint rooms.
   */
  private async acceptMac(request: Request, macId: string): Promise<Response> {
    const enroll = request.headers.get(ENROLL_HEADER) ?? "";
    const secret = this.env.RELAY_ENROLL_SECRET ?? "";
    const enrolled = secret !== "" && sameHash(await tokenHash(enroll), await tokenHash(secret));
    const bound = await this.ctx.storage.get<string>("mac_pub");
    if (bound === undefined && !enrolled) return new Response("forbidden", { status: 403 });
    // At most a few sockets may sit unauthenticated; the oldest goes first.
    const waiting = this.ctx
      .getWebSockets("mac")
      .map((ws) => ({ ws, at: ws.deserializeAttachment() as Extract<Attachment, { role: "mac" }> }))
      .filter(({ at }) => !at.authed)
      .sort((a, b) => a.at.opened - b.at.opened);
    for (const { ws } of waiting.slice(0, Math.max(0, waiting.length - MAX_UNAUTHED_MACS + 1))) close(ws, CLOSE_AUTH, "unauthorized");
    const challenge = b64url(crypto.getRandomValues(new Uint8Array(32)));
    const attachment: Attachment = { role: "mac", mac_id: macId, authed: false, challenge, opened: Date.now(), enrolled };
    const { response, server } = this.accept(attachment, ["mac"]);
    send(server, JSON.stringify({ t: "challenge", c: challenge }));
    return response;
  }

  /** The phone's pairing, if `token` is its bearer. Hashes before reading, so nothing runs between the read and the caller's use. */
  private async allowed(pairId: string, token: string | null): Promise<boolean> {
    if (!token) return false;
    const hash = await tokenHash(token);
    const want = (await this.ctx.storage.get<AllowList>("allow"))?.entries[pairId];
    return want !== undefined && sameHash(hash, want);
  }

  private async acceptPhone(request: Request, pairId: string): Promise<Response> {
    const { token, subprotocol } = bearer(request);
    if (!(await this.allowed(pairId, token))) return new Response("unauthorized", { status: 401 });
    const older = this.ctx.getWebSockets(`pair:${pairId}`);
    const { response, server } = this.accept({ role: "phone", pair_id: pairId }, ["phone", `pair:${pairId}`], subprotocol);
    for (const ws of older) close(ws, CLOSE_REPLACED, "replaced");
    const online = this.mac() !== undefined;
    const since = await this.ctx.storage.get<number>("last_seen");
    send(server, presence(online, since));
    for (const w of await this.drain(`q:${pairId}:`, QUEUE_TTL_MS)) send(server, w.frame);
    return response;
  }

  private async acceptPair(request: Request, slotId: string): Promise<Response> {
    const { token, subprotocol } = bearer(request);
    const hash = token ? await tokenHash(token) : null;
    const slot = await this.ctx.storage.get<Slot>("slot");
    if (!slot || slot.slot_id !== slotId || slot.exp <= Date.now()) {
      return new Response("gone", { status: 410 });
    }
    // A wrong token does not use the slot up.
    if (!hash || !sameHash(hash, slot.token_hash)) return new Response("unauthorized", { status: 401 });
    await this.ctx.storage.delete("slot");
    return this.accept({ role: "pair", slot_id: slotId, exp: slot.exp }, ["pair", `slot:${slotId}`], subprotocol).response;
  }

  /**
   * The service worker's notification action: one sealed frame in, the
   * Mac's sealed reply out (10 s, else 504); 409 when the Mac is away.
   */
  private async httpCommand(request: Request, pairId: string): Promise<Response> {
    const { token } = bearer(request);
    if (!(await this.allowed(pairId, token))) return new Response("unauthorized", { status: 401 });
    const text = await request.text();
    if (new TextEncoder().encode(text).length > FRAME_MAX) return new Response("frame too large", { status: 413 });
    const msg = parse(text);
    if (!msg || sealedPair(msg) !== pairId) return new Response("bad frame", { status: 400 });
    const mac = this.mac();
    if (!mac) return Response.json({ error: "mac_offline" }, { status: 409 });
    const req = b64url(crypto.getRandomValues(new Uint8Array(12)));
    const reply = new Promise<string | null>((resolve) => {
      const timer = setTimeout(() => {
        this.pending.delete(req);
        resolve(null);
      }, Number(this.env.RELAY_CMD_TIMEOUT_MS) || CMD_TIMEOUT_MS);
      this.pending.set(req, (frame) => {
        clearTimeout(timer);
        this.pending.delete(req);
        resolve(frame);
      });
    });
    send(mac, JSON.stringify({ t: "cmd_http", req, pair_id: pairId, frame: text }));
    const frame = await reply;
    if (frame === null) return Response.json({ error: "timeout" }, { status: 504 });
    return new Response(frame, { status: 200, headers: { "Content-Type": "application/json" } });
  }

  private mac(): WebSocket | undefined {
    return this.ctx.getWebSockets("mac").find((ws) => (ws.deserializeAttachment() as { authed?: boolean }).authed);
  }

  private toMac(text: string): void {
    const mac = this.mac();
    if (mac) send(mac, text);
  }

  private phones(): WebSocket[] {
    return this.ctx.getWebSockets("phone");
  }

  /** Removes and returns the live entries under a prefix, oldest first. */
  private async drain(prefix: string, ttl: number): Promise<Waiting[]> {
    const entries = await this.ctx.storage.list<Waiting>({ prefix });
    if (entries.size === 0) return [];
    await this.ctx.storage.delete([...entries.keys()]);
    const now = Date.now();
    return [...entries.values()].filter((w) => now - w.at <= ttl);
  }

  /** Stores a waiting frame under `prefix`, keeping the newest 64 frames / 1 MiB, and wakes the room when the oldest is due. */
  private async keep(prefix: string, waiting: Waiting, ttl: number): Promise<void> {
    await this.ctx.storage.put<Waiting>(seqKey(prefix, this.counter++), waiting);
    const entries = [...(await this.ctx.storage.list<Waiting>({ prefix })).entries()];
    const now = Date.now();
    let bytes = entries.reduce((n, [, w]) => n + w.frame.length, 0);
    const drop: string[] = [];
    entries.forEach(([key, w], i) => {
      const over = entries.length - drop.length > QUEUE_FRAMES || bytes > QUEUE_BYTES;
      if (now - w.at > ttl || (over && i < entries.length - 1)) {
        drop.push(key);
        bytes -= w.frame.length;
      }
    });
    if (drop.length > 0) await this.ctx.storage.delete(drop);
    await this.wakeBy(waiting.at + ttl);
  }

  private async wakeBy(at: number): Promise<void> {
    const current = await this.ctx.storage.getAlarm();
    if (current === null || at < current) await this.ctx.storage.setAlarm(at);
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    // Messages already in flight when the relay closed a socket are dropped.
    if (ws.readyState !== WebSocket.OPEN) return;
    const size = typeof message === "string" ? new TextEncoder().encode(message).length : message.byteLength;
    if (size > FRAME_MAX) return close(ws, CLOSE_TOO_BIG, "frame too large");
    let bucket = this.buckets.get(ws);
    if (!bucket) this.buckets.set(ws, (bucket = new Bucket()));
    if (!bucket.take()) return close(ws, CLOSE_RATE, "too many messages");
    const text = typeof message === "string" ? message : new TextDecoder().decode(message);
    const at = ws.deserializeAttachment() as Attachment;
    switch (at.role) {
      case "mac":
        if (!at.authed) {
          if (Date.now() - at.opened > AUTH_DEADLINE_MS) return close(ws, CLOSE_AUTH, "too slow");
          return this.authenticate(ws, at, text);
        }
        return this.fromMac(ws, at, text);
      case "phone":
        return this.fromPhone(ws, at, text);
      case "pair":
        return this.fromPairing(ws, at, text);
    }
  }

  private fromPairing(ws: WebSocket, at: Extract<Attachment, { role: "pair" }>, text: string): void {
    if (Date.now() > at.exp) return close(ws, CLOSE_AUTH, "slot expired");
    const msg = parse(text);
    if (text.length > PAIR_FRAME_MAX || typeof msg?.t !== "string" || !PHONE_PAIR_MSGS.has(msg.t)) return;
    this.toMac(JSON.stringify({ t: "pair", slot: at.slot_id, m: text }));
  }

  private async authenticate(ws: WebSocket, at: Extract<Attachment, { role: "mac" }>, text: string): Promise<void> {
    const msg = parse(text);
    const pub = typeof msg?.mac_pub === "string" ? fromB64url(msg.mac_pub) : null;
    const sig = typeof msg?.sig === "string" ? fromB64url(msg.sig) : null;
    const refuse = () => close(ws, CLOSE_AUTH, "unauthorized");
    if (msg?.t !== "auth" || !pub || !sig || pub.length !== 32) return refuse();
    const signed = new Uint8Array([...new TextEncoder().encode(`baaz-relay/1${at.mac_id}`), ...fromB64url(at.challenge)!]);
    if ((await macIdOf(pub)) !== at.mac_id || !(await verify(pub, sig, signed))) return refuse();
    const bound = await this.ctx.storage.get<string>("mac_pub");
    if (bound !== undefined ? bound !== b64url(pub) : !at.enrolled) return refuse();
    if (bound === undefined) await this.ctx.storage.put("mac_pub", b64url(pub));
    for (const other of this.ctx.getWebSockets("mac")) if (other !== ws) close(other, CLOSE_REPLACED, "replaced");
    ws.serializeAttachment({ ...at, authed: true, challenge: "" });
    send(ws, JSON.stringify({ t: "authed" }));
    for (const w of await this.drain("h:", HOLD_MS)) send(ws, w.frame);
    for (const phone of this.phones()) send(phone, presence(true));
  }

  private async fromMac(ws: WebSocket, at: Extract<Attachment, { role: "mac" }>, text: string): Promise<void> {
    const msg = parse(text);
    if (!msg) return;
    if (typeof msg.s === "string") {
      const pairId = sealedPair(msg);
      const allow = await this.ctx.storage.get<AllowList>("allow");
      if (!pairId || !allow?.entries[pairId]) return;
      const phones = this.ctx.getWebSockets(`pair:${pairId}`);
      if (phones.length > 0) for (const phone of phones) send(phone, text);
      else await this.keep(`q:${pairId}:`, { at: Date.now(), frame: text }, QUEUE_TTL_MS);
      return;
    }
    const error = (code: string) => send(ws, JSON.stringify({ t: "relay_error", code }));
    switch (msg.t) {
      case "ping":
        send(ws, JSON.stringify({ t: "pong" }));
        return;
      case "open_slot": {
        const { slot_id, token_hash, exp } = msg;
        const now = Date.now();
        if (typeof slot_id !== "string" || !PAIR_ID.test(slot_id) || typeof token_hash !== "string" || !HASH.test(token_hash)
          || typeof exp !== "number" || exp <= now || exp > now + SLOT_MAX_AHEAD_MS) {
          return error("bad_slot");
        }
        this.closePairings();
        await this.ctx.storage.put<Slot>("slot", { slot_id, token_hash, exp });
        return;
      }
      case "close_slot":
        this.closePairings();
        await this.ctx.storage.delete("slot");
        return;
      case "set_allow":
        return this.setAllow(at.mac_id, msg, error);
      case "cmd_http_reply": {
        if (typeof msg.req !== "string" || typeof msg.frame !== "string") return error("bad_reply");
        this.pending.get(msg.req)?.(msg.frame);
        return;
      }
      case "push": {
        const id = typeof msg.id === "string" ? msg.id : null;
        const push = readPush(msg);
        const outcome = push ? await sendPush(this.env, push) : { status: 0, error: "bad_push" };
        send(ws, JSON.stringify({ t: "push_result", id, ...outcome }));
        return;
      }
      case "pair": {
        if (typeof msg.slot !== "string" || typeof msg.m !== "string") return error("bad_pair");
        for (const phone of this.ctx.getWebSockets(`slot:${msg.slot}`)) send(phone, msg.m);
        return;
      }
      default:
        return error("unknown");
    }
  }

  /** A slot ends: so do the pairing sockets it let in. */
  private closePairings(): void {
    for (const ws of this.ctx.getWebSockets("pair")) close(ws, 1000, "slot closed");
  }

  private async setAllow(macId: string, msg: Json, error: (code: string) => void): Promise<void> {
    const { version, entries, sig } = msg;
    if (!Number.isSafeInteger(version) || !Array.isArray(entries) || entries.length > MAX_PAIRINGS || typeof sig !== "string") {
      return error("bad_allow");
    }
    const list: Record<string, string> = {};
    const checked: { pair_id: string; token_hash: string }[] = [];
    for (const e of entries as Json[]) {
      if (typeof e?.pair_id !== "string" || !PAIR_ID.test(e.pair_id) || typeof e.token_hash !== "string" || !HASH.test(e.token_hash)) {
        return error("bad_allow");
      }
      list[e.pair_id] = e.token_hash;
      checked.push({ pair_id: e.pair_id, token_hash: e.token_hash });
    }
    const pub = fromB64url((await this.ctx.storage.get<string>("mac_pub")) ?? "");
    const signature = fromB64url(sig);
    const signed = new TextEncoder().encode(allowMessage(macId, version as number, checked));
    if (!pub || !signature || !(await verify(pub, signature, signed))) return error("bad_allow");
    const current = await this.ctx.storage.get<AllowList>("allow");
    if (current && (version as number) <= current.version) return error("stale_allow");
    await this.ctx.storage.put<AllowList>("allow", { version: version as number, entries: list });
    // Removed (or re-keyed) phones are closed, and their waiting frames dropped.
    for (const phone of this.phones()) {
      const pairId = (phone.deserializeAttachment() as { pair_id: string }).pair_id;
      if (current?.entries[pairId] !== list[pairId]) close(phone, CLOSE_AUTH, "removed");
    }
    for (const pairId of Object.keys(current?.entries ?? {})) {
      if (list[pairId] !== current?.entries[pairId]) {
        await this.drain(`q:${pairId}:`, 0);
        await this.drain(`h:${pairId}:`, 0);
      }
    }
  }

  private async fromPhone(ws: WebSocket, at: Extract<Attachment, { role: "phone" }>, text: string): Promise<void> {
    const msg = parse(text);
    // A phone speaks only sealed frames for its own, still allowed, pairing.
    if (!msg || sealedPair(msg) !== at.pair_id) return;
    if (!(await this.ctx.storage.get<AllowList>("allow"))?.entries[at.pair_id]) return close(ws, CLOSE_AUTH, "removed");
    const mac = this.mac();
    if (mac) return send(mac, text);
    // Held while the Mac reconnects; after HOLD_MS the phone hears mac_offline.
    await this.keep(`h:${at.pair_id}:`, { at: Date.now(), frame: text, pair: at.pair_id }, HOLD_MS);
  }

  /** Expires held frames (telling their phones mac_offline) and queued ones, then sleeps until the next is due. */
  async alarm(): Promise<void> {
    const now = Date.now();
    let next = Infinity;
    const offline = new Set<string>();
    for (const [prefix, ttl] of [["h:", HOLD_MS], ["q:", QUEUE_TTL_MS]] as const) {
      const entries = await this.ctx.storage.list<Waiting>({ prefix });
      const expired: string[] = [];
      for (const [key, w] of entries) {
        if (now - w.at >= ttl) {
          expired.push(key);
          if (prefix === "h:" && w.pair) offline.add(w.pair);
        } else next = Math.min(next, w.at + ttl);
      }
      if (expired.length > 0) await this.ctx.storage.delete(expired);
    }
    for (const pair of offline) for (const phone of this.ctx.getWebSockets(`pair:${pair}`)) send(phone, JSON.stringify({ t: "mac_offline" }));
    if (next !== Infinity) await this.ctx.storage.setAlarm(next);
  }

  async webSocketClose(ws: WebSocket, code: number): Promise<void> {
    close(ws, code === 1005 || code === 1006 ? 1000 : code, "closed");
    await this.gone(ws);
  }

  /** A socket that drops without a closing handshake (a killed process, a lost network). */
  async webSocketError(ws: WebSocket): Promise<void> {
    close(ws, 1011, "error");
    await this.gone(ws);
  }

  /** A socket went away; the Mac's phones hear when it was last seen. */
  private async gone(ws: WebSocket): Promise<void> {
    const at = ws.deserializeAttachment() as Attachment;
    if (at.role === "pair") this.toMac(JSON.stringify({ t: "pair_closed", slot: at.slot_id }));
    if (at.role !== "mac" || !at.authed) return;
    // The closing socket may still be listed while it closes.
    const another = this.ctx
      .getWebSockets("mac")
      .some((other) => other !== ws && (other.deserializeAttachment() as { authed?: boolean }).authed && other.readyState === WebSocket.OPEN);
    if (another) return;
    const since = Date.now();
    await this.ctx.storage.put("last_seen", since);
    for (const phone of this.phones()) send(phone, presence(false, since));
  }
}

/** Presence as spec §1.4 names it. */
function presence(online: boolean, lastSeen?: number): string {
  return JSON.stringify({ t: "presence", mac_online: online, ...(online || lastSeen === undefined ? {} : { last_seen: lastSeen }) });
}

/** Sends unless the socket has closed meanwhile. */
function send(ws: WebSocket, text: string): void {
  try {
    ws.send(text);
  } catch {
    // Closed: the reader reconnects and catches up.
  }
}

function close(ws: WebSocket, code: number, reason: string): void {
  try {
    ws.close(code, reason);
  } catch {
    // Already closed.
  }
}

async function verify(pub: Uint8Array, sig: Uint8Array, message: Uint8Array): Promise<boolean> {
  try {
    const key = await crypto.subtle.importKey("raw", pub, { name: "Ed25519" }, false, ["verify"]);
    return await crypto.subtle.verify("Ed25519", key, sig, message);
  } catch {
    return false;
  }
}
