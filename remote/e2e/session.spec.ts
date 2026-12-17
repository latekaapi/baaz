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

test("phone_clock_skew_tolerated", async ({ page }) => {
  // This phone's clock is 20 minutes slow; commands carry the Mac's time.
  await page.clock.install({ time: new Date(Date.now() - 20 * 60_000) });
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, sim);
    await page.goto(`/s/${pairId}/sim-approval`);
    const card = page.locator("section.ask[data-kind=approval]");
    await card.locator("[data-answer=once]").click();
    await expect(card).toHaveCount(0);
    await expect(page.getByText("This command is too old")).toHaveCount(0);
  } finally {
    await sim.dispose();
  }
});

test("answered_elsewhere_first_says_so", async ({ page, browser }) => {
  // Two phones on one Mac: the second one has not yet heard that the first
  // answered when it taps. Its card goes as the news lands; the reason stays.
  const sim = new Sim({ demo: true });
  const other = await browser.newContext({ ...test.info().project.use });
  try {
    await pairPhone(page, sim);
    const phone = await other.newPage();
    let hold = false;
    const held: (() => void)[] = [];
    await other.routeWebSocket(/127\.0\.0\.1:8788/, (ws) => {
      const server = ws.connectToServer();
      server.onMessage((m) => (hold ? held.push(() => ws.send(m)) : ws.send(m)));
      ws.onMessage((m) => server.send(m));
    });
    await phone.goto(await sim.line("pair "));
    await phone.getByRole("button", { name: "Pair", exact: true }).click();
    await phone.getByRole("button", { name: "They match" }).click();
    await expect(phone.getByRole("status")).toContainText("Paired with");
    await phone.getByRole("button", { name: "Open inbox" }).click();
    await phone.getByRole("button", { name: /^Ping the bridge tool Approval/ }).click();
    const ask = phone.locator("section.ask[data-kind=approval]");
    await expect(ask).toBeVisible();

    hold = true;
    await page.getByRole("button", { name: "Open inbox" }).click();
    await page.getByRole("button", { name: "Approve once: Ping the bridge tool" }).click();
    await expect(page.getByRole("list", { name: "Needs you" }).getByRole("button", { name: /^Ping the bridge tool/ })).toHaveCount(0);
    await ask.getByRole("button", { name: "Allow once" }).click();
    hold = false;
    for (const send of held.splice(0)) send();

    await expect(ask).toHaveCount(0);
    await expect(phone.getByRole("alert")).toHaveText("Answered on the Mac.");
    await phone.screenshot({ path: test.info().outputPath("answered-on-mac.png"), fullPage: true });
  } finally {
    await other.close();
    await sim.dispose();
  }
});
