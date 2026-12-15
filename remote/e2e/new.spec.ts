// Starting a session from the phone on one of two Macs.
import { expect, test } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

test("new_session_lands_in_view", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  const laptop = new Sim({ name: "Laptop", pair: "match" });
  try {
    await pairPhone(page, studio);
    await pairPhone(page, laptop);
    await page.getByRole("button", { name: "Open inbox" }).click();
    await page.getByRole("button", { name: "New session" }).click();
    await page.getByRole("radio", { name: "Laptop" }).check();
    await page.getByRole("radio", { name: "demo" }).check();
    // Only the agents the Mac has enabled, named as the Mac names them.
    const agents = page.getByRole("group", { name: "Agent" }).getByRole("radio");
    await expect(agents).toHaveCount(2);
    await expect(page.getByRole("radio", { name: "Muse" })).toHaveCount(0);
    await page.getByRole("radio", { name: "Codex" }).check();
    await page.getByRole("textbox", { name: "What should it do?" }).fill("List the files and stop");
    await page.screenshot({ path: test.info().outputPath("new-session.png"), fullPage: true });
    await page.getByRole("button", { name: "Start" }).click();
    await expect(page).toHaveURL(/\/s\/[^/]+\/sim-new-\d+$/);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("List the files and stop");
    await expect(page.getByRole("list", { name: "Transcript" }).getByRole("listitem", { name: "You" })).toContainText("List the files and stop");
    await expect(page.locator(".sess-head")).toContainText("Laptop");
    await page.screenshot({ path: test.info().outputPath("new-session-landed.png"), fullPage: true });
  } finally {
    await studio.dispose();
    await laptop.dispose();
  }
});
