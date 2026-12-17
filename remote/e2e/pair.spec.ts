// Pairing the phone with a sim Mac through the local relay.
import { readFileSync } from "node:fs";
import { expect, test, type Page } from "@playwright/test";
import { openLink, pairPhone } from "./support/phone";
import { READ_PAIRINGS, Sim } from "./support/sim";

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
    await page.getByRole("button", { name: "Open inbox" }).click();
    await page.getByRole("link", { name: "Macs" }).click();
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

test("pasted_link_pairs", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    await sim.line("online");
    const link = await sim.line("pair ");
    await page.goto("/macs");
    await page.getByRole("textbox", { name: "Pairing link" }).fill(link);
    await page.getByRole("button", { name: "Continue" }).click();
    await expect(page).toHaveURL(/\/pair$/);
    await page.getByRole("button", { name: "Pair", exact: true }).click();
    await page.getByRole("button", { name: "They match" }).click();
    await expect(page.getByRole("status")).toHaveText("Paired with Studio Mac.");
    // The slot token never entered the history.
    expect(await page.evaluate(() => history.length)).toBeGreaterThan(0);
    await page.goBack();
    expect(page.url()).not.toContain("#");
  } finally {
    await sim.dispose();
  }
});

test("removed_phone_forgets_the_mac", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    await pairPhone(page, sim);
    // The relay closes a removed phone's socket with 4401 (spec §2.5).
    await page.routeWebSocket(/\/phone\//, (ws) => ws.close({ code: 4401, reason: "removed" }));
    await page.goto("/macs");
    await expect(page.getByRole("alert")).toHaveText("This phone was removed from Studio Mac.");
    expect(await page.evaluate(READ_PAIRINGS), "the key is deleted").toEqual([]);
    await expect(page.getByRole("list", { name: "Paired Macs" })).toHaveCount(0);
    await page.screenshot({ path: test.info().outputPath("removed.png") });
  } finally {
    await sim.dispose();
  }
});

test("phone_shows_its_build_hash", async ({ page }, info) => {
  // What the build recorded; the phone hashes what it is actually served.
  const recorded = readFileSync("pwa/dist/build-hash.txt", "utf8").trim();
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, sim);
    await page.goto("/macs");
    const app = page.getByRole("region", { name: "This app" });
    await expect(app).toContainText(`Version `);
    await expect(app.locator("[data-build]")).toHaveAttribute("data-build", recorded);
    await expect(app).toContainText(recorded.slice(0, 4));
    await app.scrollIntoViewIfNeeded();
    await page.screenshot({ path: info.outputPath("this-app.png") });
    // The Mac learns it from the phone's hello.
    await expect(sim.line(`hello ${pairId} build`)).resolves.toBe(recorded);
  } finally {
    await sim.dispose();
  }
});

test("the_build_hash_is_of_the_code_the_phone_holds", async ({ page, context }) => {
  // The hash is worked out from the files the service worker holds, not
  // from whatever the server has now: offline it is still there.
  const recorded = readFileSync("pwa/dist/build-hash.txt", "utf8").trim();
  await page.goto("/");
  await page.evaluate(async () => {
    await navigator.serviceWorker.ready;
  });
  await page.reload();
  await expect.poll(() => page.evaluate(() => !!navigator.serviceWorker.controller)).toBe(true);
  await context.setOffline(true);
  await page.goto("/macs");
  const app = page.getByRole("region", { name: "This app" });
  await expect(app.locator("[data-build]")).toHaveAttribute("data-build", recorded);
  await context.setOffline(false);
});
