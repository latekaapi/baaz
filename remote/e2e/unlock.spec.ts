// "Require unlock to approve": an approval goes only after the screen
// lock verifies the person (Chrome's virtual authenticator stands in for
// it); Deny never asks; a failed unlock sends nothing.
import { expect, test, type Page } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

/** WebAuthn refuses an IP address as the site: these tests run the app at localhost. */
async function pairAtLocalhost(page: Page, sim: Sim): Promise<string> {
  await sim.line("online");
  const link = (await sim.line("pair ")).replace("//127.0.0.1:4173", "//localhost:4173");
  await page.goto(link);
  await page.getByRole("button", { name: "Pair", exact: true }).click();
  await page.getByRole("button", { name: "They match" }).click();
  await expect(page.getByRole("status")).toContainText("Paired with");
  return sim.line("paired ");
}

async function screenLock(page: Page) {
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  const { authenticatorId } = (await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
  })) as { authenticatorId: string };
  return { verified: (yes: boolean) => cdp.send("WebAuthn.setUserVerified", { authenticatorId, isUserVerified: yes }) };
}

test("approve_needs_the_screen_lock_when_required", async ({ page }) => {
  const lock = await screenLock(page);
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairAtLocalhost(page, sim);
    await page.goto("http://localhost:4173/macs");
    const setting = page.getByRole("switch", { name: "Require unlock to approve" });
    await setting.check();
    await expect(setting).toBeChecked();
    await expect(setting, "the screen lock has answered and the setting is kept").toBeEnabled();

    // The screen lock says no: nothing is sent, the card stays.
    await lock.verified(false);
    await page.goto(`http://localhost:4173/s/${pairId}/sim-approval`);
    const card = page.locator("section.ask[data-kind=approval]");
    await card.locator("[data-answer=once]").click();
    await expect(card.getByRole("alert")).toHaveText("Unlock wasn't confirmed; nothing was sent.");
    await expect(card).toHaveCount(1);

    // It says yes: the approval goes through.
    await lock.verified(true);
    await card.locator("[data-answer=once]").click();
    await expect(card).toHaveCount(0);

    // Turned off again: approving no longer asks (the authenticator would refuse).
    await lock.verified(false);
    await page.goto("http://localhost:4173/macs");
    await setting.uncheck();
    await expect(setting).not.toBeChecked();
  } finally {
    await sim.dispose();
  }
});

test("deny_never_asks_for_the_screen_lock", async ({ page }) => {
  const lock = await screenLock(page);
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairAtLocalhost(page, sim);
    await page.goto("http://localhost:4173/macs");
    const setting = page.getByRole("switch", { name: "Require unlock to approve" });
    await setting.check();
    await expect(setting).toBeEnabled();
    await lock.verified(false);
    await page.goto("http://localhost:4173/");
    await page.getByRole("button", { name: "Deny: Ping the bridge tool" }).click();
    await expect(page.getByRole("button", { name: "Deny: Ping the bridge tool" })).toHaveCount(0);
    void pairId;
  } finally {
    await sim.dispose();
  }
});

test("refused_setup_leaves_the_switch_off", async ({ page }) => {
  // At 127.0.0.1 the browser refuses to make the credential.
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    await screenLock(page);
    await pairPhone(page, sim);
    await page.goto("/macs");
    const setting = page.getByRole("switch", { name: "Require unlock to approve" });
    await setting.click();
    await expect(page.getByRole("alert")).toHaveText("This phone couldn't set up its screen lock for Baaz.");
    await expect(setting).not.toBeChecked();
  } finally {
    await sim.dispose();
  }
});

test("accepting_a_plan_needs_the_screen_lock_too", async ({ page }) => {
  // Accepting a plan lets the agent act: it is an approval.
  const lock = await screenLock(page);
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairAtLocalhost(page, sim);
    await page.goto("http://localhost:4173/macs");
    const setting = page.getByRole("switch", { name: "Require unlock to approve" });
    await setting.check();
    await expect(setting).toBeEnabled();
    await lock.verified(false);
    await page.goto(`http://localhost:4173/s/${pairId}/sim-plan`);
    const card = page.locator("section.ask[data-kind=plan]");
    await card.getByRole("button", { name: "Accept" }).click();
    await expect(card.getByRole("alert")).toHaveText("Unlock wasn't confirmed; nothing was sent.");
    await expect(card).toHaveCount(1);
    await lock.verified(true);
    await card.getByRole("button", { name: "Accept" }).click();
    await expect(card).toHaveCount(0);
  } finally {
    await sim.dispose();
  }
});

test("inbox_approve_needs_the_screen_lock_and_off_means_off", async ({ page }) => {
  const lock = await screenLock(page);
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    await pairAtLocalhost(page, sim);
    await page.goto("http://localhost:4173/macs");
    const setting = page.getByRole("switch", { name: "Require unlock to approve" });
    await setting.check();
    await expect(setting).toBeEnabled();
    await lock.verified(false);
    // On: the inline Approve asks the lock, which says no.
    await page.goto("http://localhost:4173/");
    const approve = page.getByRole("button", { name: "Approve once: Ping the bridge tool" });
    await approve.click();
    await expect(page.getByRole("alert")).toHaveText("Unlock wasn't confirmed; nothing was sent.");
    await expect(approve).toHaveCount(1);
    // Off: the same Approve goes without asking (the lock would still say no).
    await page.goto("http://localhost:4173/macs");
    await setting.uncheck();
    await expect(setting).toBeEnabled();
    await expect(setting).not.toBeChecked();
    await page.goto("http://localhost:4173/");
    await approve.click();
    await expect(approve).toHaveCount(0);
  } finally {
    await sim.dispose();
  }
});
