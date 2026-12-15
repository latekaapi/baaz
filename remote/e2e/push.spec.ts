// A push reaches the phone's service worker as the browser would hand it
// over (decrypted: the encryption is proven in the Rust and relay tests),
// and its Approve goes through the relay's /cmd to the sim Mac.
import { expect, test, type BrowserContext, type Page } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { APP, Sim } from "./support/sim";

async function registrationId(context: BrowserContext, page: Page): Promise<string> {
  const cdp = await context.newCDPSession(page);
  const found = new Promise<string>((resolve) =>
    cdp.on("ServiceWorker.workerRegistrationUpdated", ({ registrations }: { registrations: { registrationId: string; scopeURL: string; isDeleted: boolean }[] }) => {
      const r = registrations.find((x) => x.scopeURL.startsWith(APP) && !x.isDeleted);
      if (r) resolve(r.registrationId);
    }),
  );
  await cdp.send("ServiceWorker.enable");
  const id = await found;
  (page as Page & { __cdp?: unknown }).__cdp = cdp;
  return id;
}

async function deliver(page: Page, registration: string, payload: unknown): Promise<void> {
  const cdp = (page as Page & { __cdp?: { send(m: string, p: unknown): Promise<unknown> } }).__cdp!;
  await cdp.send("ServiceWorker.deliverPushMessage", { origin: APP, registrationId: registration, data: JSON.stringify(payload) });
}

const notifications = (page: Page, tag: string) =>
  page.evaluate(async (t) => {
    const reg = await navigator.serviceWorker.ready;
    return (await reg.getNotifications({ tag: t })).map((n) => ({ title: n.title, body: n.body, actions: (n as Notification & { actions: { action: string }[] }).actions.map((a) => a.action) }));
  }, tag);

test("push_approve_goes_through_the_relay", async ({ context, page }) => {
  await context.grantPermissions(["notifications"], { origin: APP });
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, sim);
    await page.evaluate(() => navigator.serviceWorker.ready);
    const registration = await registrationId(context, page);
    // The real ask the Mac is waiting on.
    await page.goto(`/s/${pairId}/sim-approval`);
    const card = page.locator("section.ask[data-kind=approval]");
    const askId = (await card.getAttribute("data-ask"))!;
    const once = (await card.locator("[data-answer=once]").getAttribute("data-choice"))!;
    const deny = (await card.locator("[data-answer=deny]").getAttribute("data-choice"))!;
    const ask = { id: askId, kind: "approval", approve_choice: once, deny_choice: deny };
    const mac = await page.evaluate(async (pid) => {
      const db = await new Promise<IDBDatabase>((res) => {
        const r = indexedDB.open("baaz", 1);
        r.onsuccess = () => res(r.result);
      });
      const p = await new Promise<{ mac_id: string }>((res) => {
        const g = db.transaction("pairs").objectStore("pairs").get(pid);
        g.onsuccess = () => res(g.result);
      });
      db.close();
      return p.mac_id;
    }, pairId);
    const base = { mac_id: mac, pair_id: pairId, sid: "sim-approval", title: "Studio Mac · Ping the bridge tool", body: "Allow Ping via MCP server baaz" };

    // A command too long to show whole: Open only.
    await deliver(page, registration, { ...base, tag: "long", ask: { ...ask, detail: `baaz · ${"ping ".repeat(40)}` } });
    await expect.poll(() => notifications(page, "long")).toEqual([{ title: base.title, body: base.body, actions: ["open"] }]);

    // A short one: Approve and Deny, the whole command in the body.
    await deliver(page, registration, { ...base, tag: "sim-approval", ask: { ...ask, detail: "baaz · ping" } });
    await expect.poll(() => notifications(page, "sim-approval")).toEqual([{ title: base.title, body: "baaz · ping", actions: ["approve", "deny"] }]);

    // Tap Approve: the worker seals the decide and posts it to /cmd.
    const worker = context.serviceWorkers().find((w) => w.url().startsWith(APP))!;
    // Runs in the worker, whose types the page's tsconfig does not carry.
    await worker.evaluate(async () => {
      type Scope = { registration: ServiceWorkerRegistration; dispatchEvent(e: Event): boolean };
      type ClickEvent = new (type: string, init: { notification: Notification; action: string }) => Event;
      const scope = self as unknown as Scope;
      const Click = (self as unknown as { NotificationEvent: ClickEvent }).NotificationEvent;
      const [n] = await scope.registration.getNotifications({ tag: "sim-approval" });
      scope.dispatchEvent(new Click("notificationclick", { notification: n!, action: "approve" }));
    });
    await expect.poll(() => notifications(page, "sim-approval"), { timeout: 15_000 }).toEqual([{ title: base.title, body: "Approved", actions: [] }]);
    // The Mac applied it: the session no longer waits.
    await expect(card).toHaveCount(0);
    await expect(page.getByRole("list", { name: "Transcript" }).locator("[data-kind=approval]").last()).toContainText("Allowed");
  } finally {
    await sim.dispose();
  }
});
