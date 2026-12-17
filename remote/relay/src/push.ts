// Forwarding the Mac's pushes. The body is already encrypted by the Mac to
// the phone's subscription (RFC 8291); the relay adds only the VAPID JWT
// (RFC 8292, ES256) and posts to an allow-listed push service. It never
// sees p256dh/auth or the text.
import { b64url, fromB64url } from "./ids";

/** Push services the relay will post to (exact hosts, or `.suffix`). */
export const PUSH_HOSTS = ["fcm.googleapis.com", ".push.services.mozilla.com", "web.push.apple.com", ".notify.windows.com"];
export const MAX_BODY = 4096;
export const MAX_TTL = 600;
const JWT_LIFETIME_S = 12 * 3600;

export interface VapidEnv {
  VAPID_PUBLIC?: string;
  VAPID_PRIVATE?: string;
  VAPID_SUBJECT?: string;
}

export function allowedEndpoint(endpoint: string): URL | null {
  let url: URL;
  try {
    url = new URL(endpoint);
  } catch {
    return null;
  }
  if (url.protocol !== "https:" || url.port !== "" || url.username !== "" || url.password !== "") return null;
  const host = url.hostname;
  return PUSH_HOSTS.some((h) => (h.startsWith(".") ? host.endsWith(h) && host.length > h.length : host === h)) ? url : null;
}

async function signingKey(env: VapidEnv): Promise<CryptoKey> {
  const pub = fromB64url(env.VAPID_PUBLIC ?? "");
  if (!pub || pub.length !== 65 || pub[0] !== 4 || !env.VAPID_PRIVATE) throw new Error("VAPID keys missing");
  const jwk: JsonWebKey = {
    kty: "EC",
    crv: "P-256",
    x: b64url(pub.slice(1, 33)),
    y: b64url(pub.slice(33)),
    d: env.VAPID_PRIVATE,
    ext: false,
  };
  return crypto.subtle.importKey("jwk", jwk, { name: "ECDSA", namedCurve: "P-256" }, false, ["sign"]);
}

/** A VAPID JWT for one push service origin. */
export async function vapidJwt(env: VapidEnv, audience: string, now = Date.now()): Promise<string> {
  const enc = (v: unknown) => b64url(new TextEncoder().encode(JSON.stringify(v)));
  const head = `${enc({ typ: "JWT", alg: "ES256" })}.${enc({ aud: audience, exp: Math.floor(now / 1000) + JWT_LIFETIME_S, sub: env.VAPID_SUBJECT ?? "" })}`;
  const sig = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, await signingKey(env), new TextEncoder().encode(head));
  return `${head}.${b64url(new Uint8Array(sig))}`;
}

export interface PushRequest {
  endpoint: string;
  ttl: number;
  topic?: string;
  body: string;
}

export type PushOutcome = { status: number } | { status: 0; error: "endpoint_not_allowed" | "bad_push" | "unreachable" | "no_vapid" };

/** Validates a Mac's push frame. */
export function readPush(msg: Record<string, unknown>): PushRequest | null {
  const { endpoint, ttl, topic, body } = msg;
  if (typeof endpoint !== "string" || typeof body !== "string") return null;
  if (topic !== undefined && (typeof topic !== "string" || !/^[A-Za-z0-9_-]{1,32}$/.test(topic))) return null;
  return {
    endpoint,
    ttl: typeof ttl === "number" && Number.isFinite(ttl) ? Math.max(0, Math.min(MAX_TTL, Math.floor(ttl))) : MAX_TTL,
    ...(typeof topic === "string" ? { topic } : {}),
    body,
  };
}

/** Whether the relay has a usable VAPID identity (keys and a mailto:/https: subject). */
export function vapidReady(env: VapidEnv): boolean {
  return !!env.VAPID_PUBLIC && !!env.VAPID_PRIVATE && /^(mailto:|https:)/.test(env.VAPID_SUBJECT ?? "");
}

export async function send(env: VapidEnv, push: PushRequest): Promise<PushOutcome> {
  const url = allowedEndpoint(push.endpoint);
  if (!url) return { status: 0, error: "endpoint_not_allowed" };
  const body = fromB64url(push.body);
  if (!body || body.length === 0 || body.length > MAX_BODY) return { status: 0, error: "bad_push" };
  if (!vapidReady(env)) return { status: 0, error: "no_vapid" };
  let jwt: string;
  try {
    jwt = await vapidJwt(env, url.origin);
  } catch {
    return { status: 0, error: "no_vapid" };
  }
  const headers: Record<string, string> = {
    Authorization: `vapid t=${jwt}, k=${env.VAPID_PUBLIC}`,
    "Content-Encoding": "aes128gcm",
    "Content-Type": "application/octet-stream",
    TTL: String(push.ttl),
    Urgency: "high",
  };
  if (push.topic) headers.Topic = push.topic;
  try {
    const res = await fetch(url.toString(), { method: "POST", headers, body, redirect: "manual" });
    return { status: res.status };
  } catch {
    return { status: 0, error: "unreachable" };
  }
}
