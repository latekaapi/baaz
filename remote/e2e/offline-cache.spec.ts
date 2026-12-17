// What the phone keeps is sealed on the device, reads while the Mac
// sleeps under one line saying so, and says differently when the relay is
// what is out of reach.
import { expect, test, type Page } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

/** Every value in the phone's cache store, as the browser holds it. */
const rawCache = (page: Page) =>
  page.evaluate(
    () =>
      new Promise<{ key: string; sealed: boolean; text: string }[]>((resolve, reject) => {
        const req = indexedDB.open("baaz", 1);
        req.onerror = () => reject(req.error);
        req.onsuccess = () => {
          const store = req.result.transaction("cache").objectStore("cache");
          const keys = store.getAllKeys();
          const values = store.getAll();
          values.onsuccess = () => {
            const out = (values.result as unknown[]).map((v, i) => {
              const sealed = typeof v === "object" && v !== null && (v as { sealed?: number }).sealed === 1;
              const text = sealed ? new TextDecoder("latin1").decode((v as { ct: Uint8Array }).ct) : JSON.stringify(v);
              return { key: String(keys.result[i]), sealed, text };
            });
            req.result.close();
            resolve(out);
          };
        };
      }),
  );

test("the_saved_copy_is_sealed_and_reads_while_the_mac_sleeps", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, sim);
    await page.goto(`/p/${pairId}/p-demo`);
    await expect(page.getByRole("list", { name: "Sessions" }).getByRole("listitem")).toHaveCount(50);
    // The page is saved in the background; a reload before then loses it (as closing the app would).
    await expect.poll(async () => (await rawCache(page)).some((v) => v.key.startsWith("browse:"))).toBe(true);
    await page.goto(`/s/${pairId}/sim-long`);
    await expect(page.getByRole("list", { name: "Transcript" })).toContainText("Turn 399 of the long session");

    // Content is kept, and none of it in the clear.
    await expect.poll(async () => (await rawCache(page)).filter((v) => /^(list|sess|browse):/.test(v.key)).length).toBeGreaterThanOrEqual(3);
    const kept = (await rawCache(page)).filter((v) => /^(list|sess|browse):/.test(v.key));
    for (const v of kept) {
      expect(v.sealed, v.key).toBe(true);
      expect(v.text, v.key).not.toMatch(/Turn 399|Read the whole history|Quiet task|"rows"|"turns"/);
    }
    await sim.stop();

    await page.goto(`/s/${pairId}/sim-long`);
    await expect(page.getByRole("status").first()).toContainText(/^Asleep · saved copy from \d/);
    await expect(page.getByRole("list", { name: "Transcript" })).toContainText("Turn 399 of the long session");
    await expect(page.getByRole("textbox", { name: "Reply" })).toBeDisabled();
    await page.getByRole("button", { name: /^Session settings:/ }).click();
    const sheet = page.getByRole("dialog", { name: "Session settings" });
    await expect(sheet.getByRole("status")).toContainText("Change these when your Mac is reachable.");
    await expect(sheet.getByRole("radio").first()).toBeDisabled();
    await page.screenshot({ path: test.info().outputPath("asleep-session.png") });
    await sheet.getByRole("button", { name: "Done" }).click();

    await page.goto(`/p/${pairId}/p-demo`);
    await expect(page.getByRole("status")).toContainText("Studio Mac: Asleep · saved copy");
    await expect(page.getByRole("list", { name: "Sessions" }).getByRole("listitem")).toHaveCount(50);
    await page.goto("/sessions");
    await expect(page.getByRole("status")).toContainText("Studio Mac: Asleep · saved copy");
    await expect(page.getByRole("list", { name: "Recent" }).getByRole("listitem")).toHaveCount(20);
    await page.screenshot({ path: test.info().outputPath("asleep-sessions.png") });
  } finally {
    await sim.dispose();
  }
});

test("an_unreachable_relay_says_so_not_that_the_mac_sleeps", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, sim);
    await page.goto(`/s/${pairId}/sim-edit`);
    await expect(page.getByRole("list", { name: "Transcript" })).toContainText("DONE");
    // The relay refuses every socket from here on; the Mac is still up.
    await page.routeWebSocket(/\/v1\/m\//, (ws) => ws.close({ code: 1011 }));
    await page.goto(`/s/${pairId}/sim-edit`);
    await expect(page.getByRole("status").first()).toContainText("Can't reach the relay · saved copy");
    await expect(page.getByRole("status").first()).not.toContainText("Asleep");
    await expect(page.getByRole("textbox", { name: "Reply" })).toBeDisabled();
    await page.screenshot({ path: test.info().outputPath("relay-unreachable.png") });
  } finally {
    await sim.dispose();
  }
});
