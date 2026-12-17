// Every screen passes axe (WCAG 2.1 A and AA), in each state worth seeing.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { openLink, pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

async function clean(page: Page, screen: string): Promise<void> {
  const result = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
  const found = result.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`);
  expect(found, `axe on ${screen}`).toEqual([]);
}

test("axe_every_screen", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Inbox" })).toBeVisible();
  await clean(page, "inbox, nothing paired");
  await page.getByRole("link", { name: "Macs" }).click();
  await clean(page, "macs, nothing paired");
  await page.getByRole("textbox", { name: "Pairing link" }).fill("https://example.com/not-a-pairing-link");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByRole("alert")).toBeVisible();
  await clean(page, "macs, bad link");

  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    await openLink(page, sim);
    await expect(page.getByRole("list", { name: "Pairing emoji" })).toBeVisible();
    await clean(page, "pair, comparing emoji");
    await page.getByRole("button", { name: "They match" }).click();
    await expect(page.getByRole("status")).toContainText("Paired with");
    await clean(page, "pair, done");
    const pairId = await sim.line("paired ");
    await page.getByRole("button", { name: "Open inbox" }).click();
    await expect(page.getByRole("button", { name: /^Approve once/ })).toBeVisible();
    await clean(page, "inbox, three sections");
    await page.getByRole("link", { name: "Macs" }).click();
    await clean(page, "macs, one Mac");
    for (const sid of ["sim-approval", "sim-question", "sim-plan", "sim-edit", "sim-todo"]) {
      await page.goto(`/s/${pairId}/${sid}`);
      await expect(page.getByRole("list", { name: "Transcript" })).toBeVisible();
      await clean(page, `session ${sid}`);
    }
    await page.goto("/sessions");
    await expect(page.getByRole("list", { name: "Recent" })).toBeVisible();
    await clean(page, "sessions tab");
    await page.goto(`/p/${pairId}/p-demo`);
    await expect(page.getByRole("list", { name: "Sessions" }).getByRole("listitem")).toHaveCount(50);
    await clean(page, "project screen");
    await page.getByRole("switch", { name: "Archived" }).check();
    await expect(page.getByRole("list", { name: "Sessions" }).getByRole("listitem")).toHaveCount(1);
    await clean(page, "project screen, archived");
    await page.goto(`/s/${pairId}/sim-long`);
    await expect(page.getByRole("button", { name: "Earlier turns" })).toBeAttached();
    await clean(page, "session, earlier turns to read");
    await page.goto(`/s/${pairId}/sim-edit/diff`);
    await page.getByRole("button", { name: /greet\.txt/ }).click();
    await expect(page.locator("pre.hunk").first()).toBeVisible();
    await clean(page, "diff, a file open");
    await page.goto("/new");
    await page.getByRole("radio", { name: "demo" }).check();
    await clean(page, "new session");
    await sim.stop();
    await page.goto(`/s/${pairId}/sim-edit`);
    await expect(page.getByRole("status").first()).toContainText(/^Asleep · saved copy/);
    await clean(page, "session, Mac asleep");
  } finally {
    await sim.dispose();
  }
});

test("axe_pair_refused", async ({ page }) => {
  const sim = new Sim({ pair: "mismatch" });
  try {
    await openLink(page, sim);
    await expect(page.getByRole("alert")).toBeVisible();
    await clean(page, "pair, refused");
  } finally {
    await sim.dispose();
  }
});
