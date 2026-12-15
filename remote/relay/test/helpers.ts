// Test-side Mac and phone: open sockets through the Worker the way the real
// ones will, and read what comes back in order.
import { SELF } from "cloudflare:test";
import { allowMessage, b64url, fromB64url, macIdOf, tokenHash } from "../src/ids";

export const ENROLL = "test-enroll-secret";

export interface Socket {
  ws: WebSocket;
  next(): Promise<Record<string, unknown> & { raw: string }>;
  closed: Promise<{ code: number; reason: string }>;
  send(v: unknown): void;
}

export function wrap(ws: WebSocket): Socket {
  const queue: string[] = [];
  const waiting: ((s: string) => void)[] = [];
  let close!: (c: { code: number; reason: string }) => void;
  const closed = new Promise<{ code: number; reason: string }>((r) => (close = r));
  ws.addEventListener("message", (e) => {
    const text = typeof e.data === "string" ? e.data : new TextDecoder().decode(e.data as ArrayBuffer);
    const w = waiting.shift();
    if (w) w(text);
    else queue.push(text);
  });
  ws.addEventListener("close", (e) => close({ code: e.code, reason: e.reason }));
  ws.accept();
  return {
    ws,
    closed,
    send: (v) => ws.send(typeof v === "string" ? v : JSON.stringify(v)),
    next: async () => {
      const text = queue.shift() ?? (await new Promise<string>((r) => waiting.push(r)));
      return { ...(JSON.parse(text) as Record<string, unknown>), raw: text };
    },
  };
}

export async function upgrade(path: string, headers: Record<string, string> = {}): Promise<Response> {
  return SELF.fetch(`https://relay.test${path}`, { headers: { Upgrade: "websocket", ...headers } });
}

export async function open(path: string, headers: Record<string, string> = {}): Promise<Socket> {
  const res = await upgrade(path, headers);
  if (res.status !== 101 || !res.webSocket) throw new Error(`upgrade ${path}: ${res.status}`);
  return wrap(res.webSocket);
}

export interface TestMac {
  id: string;
  pub: Uint8Array;
  keys: CryptoKeyPair;
}

export async function newMac(): Promise<TestMac> {
  const keys = (await crypto.subtle.generateKey({ name: "Ed25519" }, false, ["sign", "verify"])) as CryptoKeyPair;
  const pub = new Uint8Array((await crypto.subtle.exportKey("raw", keys.publicKey)) as ArrayBuffer);
  return { id: await macIdOf(pub), pub, keys };
}

export async function authFrame(mac: TestMac, challenge: string): Promise<Record<string, unknown>> {
  const c = fromB64url(challenge)!;
  const msg = new Uint8Array([...new TextEncoder().encode(`baaz-relay/1${mac.id}`), ...c]);
  const sig = new Uint8Array(await crypto.subtle.sign("Ed25519", mac.keys.privateKey, msg));
  return { t: "auth", mac_pub: b64url(mac.pub), sig: b64url(sig) };
}

/** The upgrade headers that carry the enrollment secret. */
export const enrollHeaders = (secret = ENROLL) => ({ "X-Baaz-Enroll": secret });

/** A Mac socket, authenticated (enrolling on first use). */
export async function connectMac(mac: TestMac, enroll: string | undefined = ENROLL): Promise<Socket> {
  const s = await open(`/v1/m/${mac.id}/mac`, enroll ? enrollHeaders(enroll) : {});
  const challenge = await s.next();
  s.send(await authFrame(mac, challenge.c as string));
  const reply = await s.next();
  if (reply.t !== "authed") throw new Error(`auth: ${reply.raw}`);
  return s;
}

export function randomToken(): string {
  return b64url(crypto.getRandomValues(new Uint8Array(32)));
}

export { tokenHash };

/** The allow-list frame, signed by the Mac (protocol/relay.md). */
export async function signAllow(mac: TestMac, version: number, entries: { pair_id: string; token: string }[]): Promise<Record<string, unknown>> {
  const hashed = await Promise.all(entries.map(async (e) => ({ pair_id: e.pair_id, token_hash: await tokenHash(e.token) })));
  const msg = new TextEncoder().encode(allowMessage(mac.id, version, hashed));
  const sig = new Uint8Array(await crypto.subtle.sign("Ed25519", mac.keys.privateKey, msg));
  return { t: "set_allow", version, entries: hashed, sig: b64url(sig) };
}

/** Puts phones on the Mac's allow-list and waits until the relay has it. */
export async function allow(mac: Socket, who: TestMac, version: number, entries: { pair_id: string; token: string }[]): Promise<void> {
  mac.send(await signAllow(who, version, entries));
  mac.send({ t: "ping" });
  const reply = await mac.next();
  if (reply.t !== "pong") throw new Error(`set_allow: ${reply.raw}`);
}

/** A stand-in sealed frame: only its clear header matters to the relay. */
export function sealedFrame(pairId: string, body: string): string {
  const hdr = b64url(new TextEncoder().encode(JSON.stringify({ v: 1, p: pairId, d: "m2p", e: "1", c: 1 })));
  return JSON.stringify({ s: `${hdr}.AAAAAAAAAAAAAAAA.${body}` });
}

export async function openSlot(mac: Socket, slotId: string, token: string, exp: number): Promise<void> {
  mac.send({ t: "open_slot", slot_id: slotId, token_hash: await tokenHash(token), exp });
  mac.send({ t: "ping" });
  const reply = await mac.next();
  if (reply.t !== "pong") throw new Error(`open_slot: ${reply.raw}`);
}
