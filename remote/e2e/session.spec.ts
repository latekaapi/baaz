// A session from the phone: read its blocks, answer its ask, reply.
import { expect, test } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

test("approve_from_session", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    await pairPhone(page, sim);
    await page.getByRole("button", { name: "Open inbox" }).click();
    await page.getByRole("button", { name: /^Ping the bridge tool Approval · Studio Mac/ }).click();
    await expect(page).toHaveURL(/\/s\/[^/]+\/sim-approval$/);
    const ask = page.locator("section.ask[data-kind=approval]");
    await expect(ask).toBeVisible();
    await page.screenshot({ path: test.info().outputPath("session-approval.png"), fullPage: true });
    await ask.getByRole("button", { name: "Allow once" }).click();
    // The ask is settled on the Mac: the card goes and the transcript says so.
    await expect(ask).toHaveCount(0);
    await expect(page.getByRole("list", { name: "Transcript" }).locator("[data-kind=approval]").last()).toContainText("Allowed");
    await page.getByRole("link", { name: "Inbox" }).click();
    await expect(page.getByRole("list", { name: "Needs you" }).getByRole("button", { name: /^Ping the bridge tool/ })).toHaveCount(0);
  } finally {
    await sim.dispose();
  }
});

test("approve_from_inbox_and_reply", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    await pairPhone(page, sim);
    await page.getByRole("button", { name: "Open inbox" }).click();
    await page.getByRole("button", { name: "Approve once: Ping the bridge tool" }).click();
    await expect(page.getByRole("list", { name: "Needs you" }).getByRole("button", { name: /^Ping the bridge tool/ })).toHaveCount(0);

    await page.getByRole("button", { name: /^Fix the greeting/ }).click();
    await page.getByRole("textbox", { name: "Reply" }).fill("Now add a third line");
    await page.getByRole("button", { name: "Send" }).click();
    const transcript = page.getByRole("list", { name: "Transcript" });
    await expect(transcript.getByRole("listitem", { name: "You" }).last()).toContainText("Now add a third line");
    await expect(page.getByRole("textbox", { name: "Reply" })).toHaveValue("");
  } finally {
    await sim.dispose();
  }
});

test("each_block_kind", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, sim);
    for (const sid of ["sim-approval", "sim-question", "sim-plan", "sim-edit", "sim-todo"]) {
      await page.goto(`/s/${pairId}/${sid}`);
      await expect(page.getByRole("list", { name: "Transcript" }).getByRole("listitem").first()).toBeVisible();
      await page.screenshot({ path: test.info().outputPath(`session-${sid}.png`), fullPage: true });
    }
    // The question and the plan are answerable from the phone.
    await page.goto(`/s/${pairId}/sim-question`);
    const question = page.locator("section.ask[data-kind=question]");
    await question.getByRole("radio").first().check();
    await question.getByRole("button", { name: "Answer" }).click();
    await expect(question).toHaveCount(0);
    await page.goto(`/s/${pairId}/sim-plan`);
    await page.locator("section.ask[data-kind=plan]").getByRole("button", { name: "Accept" }).click();
    await expect(page.locator("section.ask[data-kind=plan]")).toHaveCount(0);
  } finally {
    await sim.dispose();
  }
});
