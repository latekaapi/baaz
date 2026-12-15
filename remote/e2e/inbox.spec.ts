// The inbox across two sim Macs, and a Mac going to sleep.
import { expect, test } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

test("inbox_merges_two_macs", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  const laptop = new Sim({ name: "Laptop", pair: "match" });
  try {
    await pairPhone(page, studio);
    await pairPhone(page, laptop);
    await page.getByRole("button", { name: "Open inbox" }).click();
    // Both Macs serve sessions with the same ids; each keeps its own row.
    const needs = page.getByRole("list", { name: "Needs you" });
    await expect(needs.getByRole("listitem")).toHaveCount(6);
    await expect(needs.locator("[data-mac]").filter({ hasText: "Studio Mac" })).toHaveCount(3);
    await expect(needs.locator("[data-mac]").filter({ hasText: "Laptop" })).toHaveCount(3);
    await expect(needs.getByRole("button", { name: /^Ping the bridge tool Approval · Laptop/ })).toBeVisible();
    await expect(page.getByRole("list", { name: "Finished" }).getByRole("listitem")).toHaveCount(4);
    await page.screenshot({ path: test.info().outputPath("inbox-two-macs.png"), fullPage: true });
    await page.getByRole("link", { name: "Macs" }).click();
    const macs = page.getByRole("list", { name: "Paired Macs" });
    await expect(macs.getByRole("listitem").filter({ hasText: "Studio Mac" })).toContainText("Online · 3 waiting");
    await expect(macs.getByRole("listitem").filter({ hasText: "Laptop" })).toContainText("Online · 3 waiting");
  } finally {
    await studio.dispose();
    await laptop.dispose();
  }
});

test("mac_offline_shows_asleep", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  const laptop = new Sim({ name: "Laptop", pair: "match" });
  try {
    await pairPhone(page, studio);
    await pairPhone(page, laptop);
    await page.getByRole("button", { name: "Open inbox" }).click();
    await expect(page.getByRole("list", { name: "Needs you" }).getByRole("listitem")).toHaveCount(6);
    await laptop.stop();
    // The relay tells the phone; the Laptop's rows stay, marked asleep.
    await page.getByRole("link", { name: "Macs" }).click();
    const macs = page.getByRole("list", { name: "Paired Macs" });
    await expect(macs.getByRole("listitem").filter({ hasText: "Laptop" })).toContainText(/Asleep since \d{1,2}:\d{2}/);
    await expect(macs.getByRole("listitem").filter({ hasText: "Studio Mac" })).toContainText("Online");
    await page.screenshot({ path: test.info().outputPath("macs-asleep.png") });
    await page.getByRole("link", { name: "Inbox" }).click();
    const laptopRows = page.getByRole("list", { name: "Needs you" }).locator("[data-mac]").filter({ hasText: "Laptop" });
    await expect(laptopRows).toHaveCount(3);
    await expect(laptopRows.first()).toContainText("Asleep since");
    // It wakes: the same Mac again from the same state.
    const back = new Sim({ name: "Laptop", state: laptop.state });
    try {
      await back.line("online");
      await page.getByRole("link", { name: "Macs" }).click();
      await expect(macs.getByRole("listitem").filter({ hasText: "Laptop" })).toContainText("Online");
    } finally {
      await back.stop();
    }
  } finally {
    await studio.dispose();
    await laptop.dispose();
  }
});
