// Pairing the phone with a sim Mac through the local relay.
import { expect, test, type Page } from "@playwright/test";
import { READ_PAIRINGS, Sim } from "./support/sim";

async function openLink(page: Page, sim: Sim): Promise<void> {
  await sim.line("online");
  const link = await sim.line("pair ");
  await page.goto(link);
  // The slot token leaves the address bar as soon as it is read.
  await expect(page).toHaveURL(/\/pair$/);
  await page.getByRole("button", { name: "Pair", exact: true }).click();
}

const emojiOnPhone = (page: Page) => page.getByRole("list", { name: "Pairing emoji" }).locator(".sas-emoji").allTextContents();

test("pairs_with_a_mac_and_keeps_the_key_unreadable", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    await openLink(page, sim);
    const onMac = (await sim.line("sas ")).split(" ");
    await expect(page.getByRole("list", { name: "Pairing emoji" })).toBeVisible();
    expect(await emojiOnPhone(page)).toEqual(onMac);
    await page.screenshot({ path: test.info().outputPath("pair-emoji.png") });
    await page.getByRole("button", { name: "They match" }).click();
    await expect(page.getByRole("status")).toHaveText("Paired with Studio Mac.");
    const pairId = await sim.line("paired ");
    await page.getByRole("button", { name: "Done" }).click();
    await expect(page.getByRole("list", { name: "Paired Macs" })).toContainText("Studio Mac");
    await page.screenshot({ path: test.info().outputPath("pair-done.png") });
    const kept = await page.evaluate(READ_PAIRINGS);
    expect(kept).toEqual([{ pair_id: pairId, mac_name: "Studio Mac", extractable: false, algorithm: "HKDF", exported: false }]);
  } finally {
    await sim.dispose();
  }
});

test("pair_mismatch_aborts", async ({ page }) => {
  // The person on the phone says the emoji differ.
  const sim = new Sim({ pair: "match" });
  try {
    await openLink(page, sim);
    await expect(page.getByRole("list", { name: "Pairing emoji" })).toBeVisible();
    await page.getByRole("button", { name: "They don't match" }).click();
    await expect(page.getByRole("alert")).toContainText("didn't match. Nothing was saved.");
    expect(await sim.line("pair_failed")).toBeTruthy();
    expect(await page.evaluate(READ_PAIRINGS)).toEqual([]);
  } finally {
    await sim.dispose();
  }

  // The owner says so on the Mac: the phone stops too.
  const refusing = new Sim({ pair: "mismatch" });
  try {
    await openLink(page, refusing);
    await expect(page.getByRole("alert")).toContainText("The Mac stopped pairing. Nothing was saved.");
    expect(await refusing.line("pair_failed")).toBe("mismatch");
    await page.screenshot({ path: test.info().outputPath("pair-refused.png") });
    expect(await page.evaluate(READ_PAIRINGS)).toEqual([]);
  } finally {
    await refusing.dispose();
  }
});
