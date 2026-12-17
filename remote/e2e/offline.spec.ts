// What the phone can still read while its Mac sleeps, and what it says
// when the browser has cleared its storage.
import { expect, test } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

test("offline_mac_readable", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, sim);
    await page.getByRole("button", { name: "Open inbox" }).click();
    await expect(page.getByRole("list", { name: "Needs you" }).getByRole("listitem")).toHaveCount(3);
    await page.getByRole("button", { name: /^Fix the greeting/ }).click();
    await expect(page.getByRole("list", { name: "Transcript" })).toContainText("DONE");
    await sim.stop();

    // A fresh start with the Mac asleep: the list and the opened session come from the phone.
    await page.goto("/");
    await expect(page.getByRole("list", { name: "Needs you" }).getByRole("listitem")).toHaveCount(3);
    await expect(page.getByRole("list", { name: "Needs you" }).getByRole("listitem").first()).toContainText("Asleep since");
    await page.goto(`/s/${pairId}/sim-edit`);
    await expect(page.getByRole("status")).toContainText(/^Asleep · saved copy from \d/);
    await expect(page.getByRole("list", { name: "Transcript" })).toContainText("DONE");
    await expect(page.getByRole("textbox", { name: "Reply" })).toBeDisabled();
    await page.screenshot({ path: test.info().outputPath("offline-session.png"), fullPage: true });
    // A session never opened on this phone isn't there.
    await page.goto(`/s/${pairId}/sim-todo`);
    await expect(page.getByText("This session isn't saved on this phone.")).toBeVisible();

    // The browser clears the phone's storage.
    await page.evaluate(
      () =>
        new Promise<void>((resolve) => {
          const req = indexedDB.deleteDatabase("baaz");
          req.onsuccess = req.onerror = req.onblocked = () => resolve();
        }),
    );
    await page.goto("/macs");
    await expect(page.getByRole("alert")).toHaveText("This phone forgot its pairings — pair again.");
    await page.screenshot({ path: test.info().outputPath("storage-evicted.png") });
  } finally {
    await sim.dispose();
  }
});
