// Pushes and notification taps in the phone's service worker, as the
// browser would hand them over (CDP delivers the decrypted payload).
import type { BrowserContext, Page } from "@playwright/test";
import { APP } from "./sim";

/**
 * This page's push registration. CDP reports every context's workers, so it
 * is the registration whose activated version controls this page.
 */
export async function registrationId(context: BrowserContext, page: Page): Promise<string> {
  const cdp = await context.newCDPSession(page);
  const { targetInfo } = (await cdp.send("Target.getTargetInfo")) as { targetInfo: { targetId: string } };
  type Version = { registrationId: string; status: string; controlledClients?: string[] };
  const found = new Promise<string>((resolve) =>
    cdp.on("ServiceWorker.workerVersionUpdated", ({ versions }: { versions: Version[] }) => {
      const v = versions.find((x) => x.status === "activated" && (x.controlledClients ?? []).includes(targetInfo.targetId));
      if (v) resolve(v.registrationId);
    }),
  );
  await cdp.send("ServiceWorker.enable");
  const id = await found;
  (page as Page & { __cdp?: unknown }).__cdp = cdp;
  return id;
}

export async function deliver(page: Page, registration: string, payload: unknown): Promise<void> {
  const cdp = (page as Page & { __cdp?: { send(m: string, p: unknown): Promise<unknown> } }).__cdp!;
  await cdp.send("ServiceWorker.deliverPushMessage", { origin: APP, registrationId: registration, data: JSON.stringify(payload) });
}

export const notifications = (page: Page, tag: string) =>
  page.evaluate(async (t) => {
    const reg = await navigator.serviceWorker.ready;
    return (await reg.getNotifications({ tag: t })).map((n) => ({ title: n.title, body: n.body, actions: (n as Notification & { actions: { action: string }[] }).actions.map((a) => a.action) }));
  }, tag);

/** Taps a notification's action in the worker (CDP has no notification clicks). */
export async function tapInWorker(context: BrowserContext, tag: string, action: string): Promise<void> {
  const worker = context.serviceWorkers().find((w) => w.url().startsWith(APP))!;
  // Runs in the worker, whose types the page's tsconfig does not carry.
  await worker.evaluate(
    async ([t, a]) => {
      type Scope = { registration: ServiceWorkerRegistration; dispatchEvent(e: Event): boolean };
      type ClickEvent = new (type: string, init: { notification: Notification; action: string }) => Event;
      const scope = self as unknown as Scope;
      const Click = (self as unknown as { NotificationEvent: ClickEvent }).NotificationEvent;
      const [n] = await scope.registration.getNotifications({ tag: t });
      scope.dispatchEvent(new Click("notificationclick", { notification: n!, action: a }));
    },
    [tag, action] as const,
  );
}

/** Waits until the worker is activated: a push delivered before then is lost. */
export const workerActive = (page: Page) => page.evaluate(async () => (await navigator.serviceWorker.ready).active?.state);
