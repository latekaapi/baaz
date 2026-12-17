/// <reference lib="webworker" />
// The service worker: precaches the built shell so the app opens offline.
// All data comes over the socket, so nothing else is cached here. Push and
// its notification actions are in sw-push.ts.
import { installPush, type PushScope } from "./sw-push";
import { listPairings, readNotifyApprove, readSkew, readUnlock } from "./store";

declare const self: ServiceWorkerGlobalScope;

installPush(self as unknown as PushScope, {
  pairing: async (pairId) => (await listPairings()).find((p) => p.pair_id === pairId),
  fetch: (input, init) => fetch(input, init),
  skew: async (pairId) => (await readSkew(pairId)) ?? 0,
  unlockRequired: async () => (await readUnlock()) !== undefined,
  approveFromNotification: readNotifyApprove,
  now: () => Date.now(),
});

// Filled in at build time (vite.config.ts) with every built file.
const FILES: string[] = [__PRECACHE_FILES__];
const CACHE = `baaz-shell-${__PRECACHE_VERSION__}`;

self.addEventListener("install", (event) => {
  event.waitUntil(
    (async () => {
      const cache = await caches.open(CACHE);
      await cache.addAll(FILES);
      await self.skipWaiting();
    })(),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      for (const name of await caches.keys()) if (name.startsWith("baaz-shell-") && name !== CACHE) await caches.delete(name);
      await self.clients.claim();
    })(),
  );
});

self.addEventListener("fetch", (event) => {
  const request = event.request;
  if (request.method !== "GET") return;
  const url = new URL(request.url);
  if (url.origin !== location.origin || url.pathname.startsWith("/v1/")) return;
  event.respondWith(
    (async () => {
      const cache = await caches.open(CACHE);
      // Navigations open the app shell; files come from the precache first.
      // The shell's files are immutable, so a Vary header must not miss them.
      const hit = await cache.match(request.mode === "navigate" ? "/" : request, { ignoreVary: true });
      return hit ?? fetch(request);
    })(),
  );
});
