// A long session opens at its newest turns and reads back page by page as
// the person scrolls up, keeping their place; new turns land at the end.
import { expect, test } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

test("a_400_turn_session_opens_at_its_end_and_pages_back_keeping_position", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, studio);
    await page.goto(`/s/${pairId}/sim-long`);
    const transcript = page.getByRole("list", { name: "Transcript" });
    const turns = transcript.getByRole("listitem");
    await expect(turns.last()).toContainText("Turn 399 of the long session");
    await expect(turns.filter({ hasText: /^Turn \d+ of the long session$/ })).toHaveCount(30);
    await expect(transcript).toHaveAttribute("data-first", "370");
    // Opened at the end: the newest turn is on screen.
    await expect(turns.last()).toBeInViewport();
    await page.screenshot({ path: test.info().outputPath("history-opened.png") });

    // Scrolling up to the top reads the page before, and the turn that was
    // at the top stays where it was on screen.
    const anchor = transcript.getByText("Turn 370 of the long session", { exact: true });
    await page.evaluate(() => window.scrollTo({ top: 0 }));
    await expect(transcript).toHaveAttribute("data-first", "340");
    await expect(anchor).toBeInViewport();
    await expect(transcript.getByText("Turn 340 of the long session", { exact: true })).not.toBeInViewport();
    await page.screenshot({ path: test.info().outputPath("history-one-page-back.png") });

    // All the way back.
    for (let i = 0; i < 20 && (await transcript.getAttribute("data-first")) !== "0"; i++) {
      const before = await transcript.getAttribute("data-first");
      await page.evaluate(() => window.scrollTo({ top: 0 }));
      await expect(transcript).not.toHaveAttribute("data-first", before!);
      // Each page keeps the place: the turn that was on top is still on screen.
      await expect(transcript.getByText(`Turn ${before} of the long session`, { exact: true })).toBeInViewport();
    }
    await expect(transcript).toHaveAttribute("data-first", "0");
    await expect(turns).toHaveCount(400);
    await expect(turns.first()).toContainText("Turn 0 of the long session");
    await expect(page.getByRole("button", { name: "Earlier turns" })).toHaveCount(0);

    // A new turn lands at the end, in its place.
    await page.getByRole("textbox", { name: "Reply" }).fill("One more thing");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(turns.nth(400)).toContainText("One more thing");
    await expect(turns.last()).not.toContainText("Turn 399");
  } finally {
    await studio.dispose();
  }
});
