// A push reaches the phone's service worker as the browser would hand it
// over (decrypted: the encryption is proven in the Rust and relay tests),
// and its Approve goes through the relay's /cmd to the sim Mac.
import { expect, test, type BrowserContext, type Page } from "@playwright/test";
import { open } from "../pwa/src/proto/seal";
import { KeyHolder } from "./support/attacker";
import { allowNotificationApprove, pairPhone } from "./support/phone";
import { deliver, notifications, registrationId, tapInWorker } from "./support/push";
import { APP, Sim } from "./support/sim";

test("push_approve_goes_through_the_relay", async ({ context, page }) => {
  await context.grantPermissions(["notifications"], { origin: APP });
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, sim);
    // A push delivered before the worker is activated is lost.
    await expect.poll(() => page.evaluate(async () => (await navigator.serviceWorker.ready).active?.state)).toBe("activated");
    const registration = await registrationId(context, page);
    const macOf = (pid: string) =>
      page.evaluate(async (pid) => {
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
      }, pid);
    // Until the person turns it on, a notification only opens the app: on
    // Android its buttons work from the lock screen.
    const fresh = { mac_id: await macOf(pairId), pair_id: pairId, sid: "sim-approval", title: "Studio Mac · Ping", body: "Allow Ping", tag: "fresh" };
    const freshPush = { ...fresh, ask: { id: "a-0", kind: "approval", approve_choice: "x", deny_choice: "y", detail: "baaz · ping" } };
    await deliver(page, registration, freshPush);
    // CDP's delivery (test plumbing, not the push service) can drop the first push of a
    // run: if nothing shows in 8 s, it is delivered once more. The worker is checked the same.
    await expect.poll(() => notifications(page, "fresh"), { timeout: 8_000 }).toHaveLength(1).catch(() => deliver(page, registration, freshPush));
    await expect.poll(() => notifications(page, "fresh"), { timeout: 15_000 }).toEqual([{ title: fresh.title, body: fresh.body, actions: ["open"] }]);
    await allowNotificationApprove(page);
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
    // CDP's delivery (test plumbing, not the push service) has once dropped the first push
    // in a full run: if nothing shows in 8 s, it is delivered once more. The worker's
    // handling is what is checked, and it is checked the same way.
    const shown = () => notifications(page, "long");
    await expect.poll(shown, { timeout: 8_000 }).toHaveLength(1).catch(async () => {
      await deliver(page, registration, { ...base, tag: "long", ask: { ...ask, detail: `baaz · ${"ping ".repeat(40)}` } });
    });
    await expect.poll(shown, { timeout: 15_000 }).toEqual([{ title: base.title, body: base.body, actions: ["open"] }]);

    // A short one: Approve and Deny, the whole command in the body.
    await deliver(page, registration, { ...base, tag: "sim-approval", ask: { ...ask, detail: "baaz · ping" } });
    await expect.poll(() => notifications(page, "sim-approval")).toEqual([{ title: base.title, body: "baaz · ping", actions: ["approve", "deny"] }]);

    // Every frame the worker posts to /cmd, as the relay receives it.
    const posted: string[] = [];
    await context.route("**/cmd", async (route) => {
      posted.push(route.request().postData() ?? "");
      await route.fulfill({ response: await route.fetch() });
    });
    const wider = await card.locator("[data-answer=this_session], [data-answer=always_here]").evaluateAll((els) => els.map((e) => e.getAttribute("data-choice")));

    // Tap Approve: the worker seals the decide and posts it to /cmd.
    await tapInWorker(context, "sim-approval", "approve");
    await expect.poll(() => notifications(page, "sim-approval"), { timeout: 15_000 }).toEqual([{ title: base.title, body: "Approved", actions: [] }]);
    // The Mac applied it: the session no longer waits.
    await expect(card).toHaveCount(0);
    await expect(page.getByRole("list", { name: "Transcript" }).locator("[data-kind=approval]").last()).toContainText("Allowed");
    // What was sent is the card's Once answer, never This session or Always.
    expect(posted).toHaveLength(1);
    const phone = await KeyHolder.of(sim, page, pairId);
    const opened = await open(phone.keys, "p2m", posted[0]!);
    expect(opened.ok).toBe(true);
    const sent = JSON.parse(new TextDecoder().decode((opened as { plain: Uint8Array }).plain)) as { op: string; choice: string };
    expect(sent).toMatchObject({ op: "decide", choice: once });
    // (The sim's demo ask offers only Once and Deny; the worker test covers wider answers.)
    expect(wider).not.toContain(sent.choice);
  } finally {
    await sim.dispose();
  }
});
