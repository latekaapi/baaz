// Browsing every Mac's projects and sessions from the Sessions tab, and one
// project's sessions a page at a time.
import { expect, test } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

test("sessions_tab_lists_projects_recent_and_searches_two_macs", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  const laptop = new Sim({ name: "Laptop", pair: "match" });
  try {
    await pairPhone(page, studio);
    await pairPhone(page, laptop);
    await page.getByRole("button", { name: "Open inbox" }).click();
    await page.getByRole("navigation", { name: "Screens" }).getByRole("link", { name: "Sessions" }).click();
    await expect(page).toHaveURL(/\/sessions$/);

    const projects = page.getByRole("list", { name: "Projects" }).getByRole("listitem");
    await expect(projects).toHaveCount(4);
    await expect(projects.filter({ hasText: "Studio Mac" })).toHaveCount(2);
    // Counted as the Mac counts them: the archived session is not one.
    await expect(projects.filter({ hasText: "Laptop" }).filter({ hasText: "notes" })).toContainText("1 session");
    await expect(projects.filter({ hasText: "Laptop" }).filter({ hasText: "demo" })).toContainText("65 sessions");
    await expect(projects.filter({ hasText: "Laptop" }).filter({ hasText: "demo" }).getByRole("img", { name: "Needs you" })).toBeVisible();
    await expect(page.getByRole("list", { name: "Recent" }).getByRole("listitem")).toHaveCount(20);
    await page.screenshot({ path: test.info().outputPath("sessions-tab.png"), fullPage: true });

    const macs = page.getByRole("group", { name: "Macs" });
    await macs.getByRole("button", { name: "Laptop" }).click();
    await expect(macs.getByRole("button", { name: "Laptop" })).toHaveAttribute("aria-pressed", "true");
    await expect(projects).toHaveCount(2);
    await expect(projects.filter({ hasText: "Studio Mac" })).toHaveCount(0);

    await page.getByRole("searchbox", { name: "Search sessions" }).fill("whole history");
    const results = page.getByRole("list", { name: "Results" }).getByRole("listitem");
    await expect(results).toHaveCount(1);
    await expect(results).toContainText("Read the whole history");
    await macs.getByRole("button", { name: "All Macs" }).click();
    await expect(results).toHaveCount(2);
    await page.screenshot({ path: test.info().outputPath("sessions-search.png"), fullPage: true });
    await page.getByRole("searchbox", { name: "Search sessions" }).fill("nothing is called this");
    await expect(page.getByText('No sessions match "nothing is called this".')).toBeVisible();
  } finally {
    await studio.dispose();
    await laptop.dispose();
  }
});

test("project_screen_pages_newest_first_and_shows_archived", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, studio);
    await page.goto("/sessions");
    await page.getByRole("list", { name: "Projects" }).getByRole("button", { name: /^demo/ }).click();
    await expect(page).toHaveURL(new RegExp(`/p/${pairId}/p-demo$`));
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("demo");
    await expect(page.getByText("Studio Mac · 65 sessions")).toBeVisible();

    const rows = page.getByRole("list", { name: "Sessions" }).getByRole("listitem");
    // One page first, newest first.
    await expect(rows).toHaveCount(50);
    await expect(rows.first()).toContainText("Ping the bridge tool");
    // The rest as the end of the list scrolls into view.
    await page.getByRole("button", { name: "Load more" }).scrollIntoViewIfNeeded();
    await expect(rows).toHaveCount(65);
    await expect(rows.last()).toContainText("Quiet task 59");
    await expect(page.getByRole("button", { name: "Load more" })).toHaveCount(0);
    await page.screenshot({ path: test.info().outputPath("project-paged.png"), fullPage: true });

    await page.getByRole("switch", { name: "Archived" }).check();
    await expect(rows).toHaveCount(1);
    await expect(rows).toContainText("Tidy the old branch");
    await expect(rows).toContainText("Archived");
    await page.screenshot({ path: test.info().outputPath("project-archived.png"), fullPage: true });

    await page.getByRole("button", { name: "New session here" }).click();
    await expect(page).toHaveURL(new RegExp(`/new\\?mac=${pairId}&project=p-demo$`));
  } finally {
    await studio.dispose();
  }
});
