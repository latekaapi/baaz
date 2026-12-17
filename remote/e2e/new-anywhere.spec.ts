// A new session in any project on any Mac, with its agent, model, effort
// and permissions, from a project's "New session here" deep link.
import { expect, test } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

test("new_session_here_fills_the_mac_and_project_and_takes_every_pick", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  const laptop = new Sim({ name: "Laptop", pair: "match" });
  try {
    await pairPhone(page, studio);
    const laptopId = await pairPhone(page, laptop);
    await page.goto(`/p/${laptopId}/p-notes`);
    await page.getByRole("button", { name: "New session here" }).click();
    await expect(page).toHaveURL(new RegExp(`/new\\?mac=${laptopId}&project=p-notes$`));
    await expect(page.getByRole("radio", { name: "Laptop" })).toBeChecked();
    await expect(page.getByRole("radio", { name: "notes" })).toBeChecked();

    await page.getByRole("radio", { name: "Codex" }).check();
    await expect(page.getByRole("group", { name: "Permissions" }).getByRole("radio", { name: /Full access/i })).toHaveCount(0);
    await page.getByRole("group", { name: "Model" }).getByRole("radio", { name: "GPT-5 mini" }).check();
    await page.getByRole("group", { name: "Effort" }).getByRole("radio", { name: "High" }).check();
    await page.getByRole("group", { name: "Permissions" }).getByRole("radio", { name: "Read-only" }).check();
    await page.getByRole("textbox", { name: "What should it do?" }).fill("Summarise the notes");
    await page.screenshot({ path: test.info().outputPath("new-anywhere.png"), fullPage: true });
    await page.getByRole("button", { name: "Start" }).click();

    await expect(page).toHaveURL(new RegExp(`/s/${laptopId}/sim-new-\\d+$`));
    await expect(page.locator(".sess-head")).toContainText("Laptop");
    await expect(page.locator(".status-line")).toHaveText("GPT-5 mini · High · Read-only");
    await page.goto(`/p/${laptopId}/p-notes`);
    await expect(page.getByRole("list", { name: "Sessions" })).toContainText("Summarise the notes");
  } finally {
    await studio.dispose();
    await laptop.dispose();
  }
});

test("a_mode_wider_than_the_projects_default_is_refused_in_the_macs_words", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, studio);
    await page.goto(`/new?mac=${pairId}&project=p-notes`);
    await page.getByRole("radio", { name: "Codex" }).check();
    // Notes asks before it runs anything when started from a phone: Auto is wider.
    await page.getByRole("group", { name: "Permissions" }).getByRole("radio", { name: "Auto" }).check();
    await page.getByRole("textbox", { name: "What should it do?" }).fill("Run everything");
    await page.getByRole("button", { name: "Start" }).click();
    await expect(page.getByRole("alert")).not.toBeEmpty();
    await expect(page).toHaveURL(/\/new\?/);
  } finally {
    await studio.dispose();
  }
});
