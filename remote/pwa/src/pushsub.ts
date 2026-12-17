// The phone's push subscription (spec §2.3 step 6, §2.6): once the person
// has allowed notifications, subscribe with the relay's VAPID key and give
// the Mac {endpoint, p256dh, auth}, sealed. The relay never sees the keys.

export interface PushSub {
  endpoint: string;
  p256dh: string;
  auth: string;
}

interface Subscription {
  endpoint: string;
  getKey(name: "p256dh" | "auth"): ArrayBuffer | null;
}

export interface PushEnv {
  permission(): NotificationPermission | "unsupported";
  /** The page's push manager, or null without a service worker or push. */
  manager(): Promise<{
    getSubscription(): Promise<Subscription | null>;
    subscribe(o: { userVisibleOnly: true; applicationServerKey: BufferSource }): Promise<Subscription>;
  } | null>;
  fetch: typeof fetch;
}

const b64url = (buf: ArrayBuffer) => {
  let bin = "";
  for (const b of new Uint8Array(buf)) bin += String.fromCharCode(b);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
};

const unb64url = (text: string) => Uint8Array.from(atob(text.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));

/** The relay's HTTP origin for a ws:// or wss:// relay. */
export const httpOf = (relay: string) => relay.replace(/^ws(s?):\/\//, "http$1://");

/** This phone's subscription for `relay`, subscribing if needed; null when notifications are off or unavailable. */
export async function pushSubscription(relay: string, env: PushEnv): Promise<PushSub | null> {
  if (env.permission() !== "granted") return null;
  const manager = await env.manager();
  if (!manager) return null;
  let sub = await manager.getSubscription();
  if (!sub) {
    const r = await env.fetch(`${httpOf(relay)}/v1/vapid`).catch(() => null);
    if (!r?.ok) return null;
    const { key } = (await r.json()) as { key?: string };
    if (typeof key !== "string") return null;
    sub = await manager.subscribe({ userVisibleOnly: true, applicationServerKey: unb64url(key) });
  }
  const p256dh = sub.getKey("p256dh");
  const auth = sub.getKey("auth");
  if (!p256dh || !auth) return null;
  return { endpoint: sub.endpoint, p256dh: b64url(p256dh), auth: b64url(auth) };
}

/** The browser's own push environment. */
export const browserPush: PushEnv = {
  permission: () => (typeof Notification === "undefined" ? "unsupported" : Notification.permission),
  manager: async () => {
    if (!("serviceWorker" in navigator)) return null;
    const reg = await navigator.serviceWorker.getRegistration();
    return reg?.pushManager ?? null;
  },
  fetch: (input, init) => fetch(input, init),
};
