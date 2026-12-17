// A session's settings from its header: model, effort, permissions and
// plan where its agent has them, never Full access, and a kept session's
// settings waiting until a message wakes it.
import { expect, test } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

test("controls_sheet_changes_a_live_session_and_never_offers_full_access", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, studio);
    await page.goto(`/s/${pairId}/sim-edit`);
    const status = page.getByRole("button", { name: /^Session settings:/ });
    await expect(status).toBeVisible();
    await status.click();
    const sheet = page.getByRole("dialog", { name: "Session settings" });
    await expect(sheet).toBeVisible();
    await expect(sheet.getByRole("radio")).not.toHaveCount(0);
    await expect(sheet.getByRole("radio", { name: /Full access/i })).toHaveCount(0);
    await expect(sheet.getByText("Full access is only set on the Mac.")).toBeVisible();

    await sheet.getByRole("group", { name: "Model" }).getByRole("radio", { name: "Opus" }).check();
    await expect(status).toHaveAccessibleName(/Opus/);
    await sheet.getByRole("group", { name: "Effort" }).getByRole("radio", { name: "High" }).check();
    await expect(status).toHaveAccessibleName(/Opus · High/);
    await sheet.getByRole("group", { name: "Permissions" }).getByRole("radio", { name: "Read-only" }).check();
    await expect(status).toHaveAccessibleName(/Opus · High · Read-only/);
    await sheet.getByRole("switch", { name: "Plan mode" }).check();
    await expect(status).toHaveAccessibleName(/Read-only · Plan$/);
    await expect(sheet.getByRole("alert")).toHaveCount(0);
    await page.screenshot({ path: test.info().outputPath("controls-sheet.png") });
    await sheet.getByRole("button", { name: "Done" }).click();
    await expect(sheet).toBeHidden();
    await expect(page.locator(".status-line")).toHaveText("Opus · High · Read-only · Plan");

    // An agent without plan mode shows no plan switch.
    await page.goto(`/s/${pairId}/sim-long`);
    await page.getByRole("button", { name: /^Session settings:/ }).click();
    await expect(page.getByRole("dialog", { name: "Session settings" }).getByRole("group", { name: "Model" }).getByRole("radio", { name: "GPT-5 mini" })).toBeVisible();
    await expect(page.getByRole("switch", { name: "Plan mode" })).toHaveCount(0);
  } finally {
    await studio.dispose();
  }
});

test("a_kept_session_says_to_wake_it_before_its_settings_change", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, studio);
    await page.goto(`/s/${pairId}/sim-quiet-00`);
    await page.getByRole("button", { name: /^Session settings:/ }).click();
    const sheet = page.getByRole("dialog", { name: "Session settings" });
    await expect(sheet.getByRole("status")).toHaveText("Send a message to wake this session, then change these.");
    await expect(sheet.getByRole("radio")).toHaveCount(0);
    await page.screenshot({ path: test.info().outputPath("controls-kept.png") });
    await sheet.getByRole("button", { name: "Done" }).click();

    await page.getByRole("textbox", { name: "Reply" }).fill("Carry on");
    await page.getByRole("button", { name: "Send" }).click();
    await page.getByRole("button", { name: /^Session settings:/ }).click();
    await expect(sheet.getByRole("status")).toHaveCount(0);
    await expect(sheet.getByRole("group", { name: "Model" }).getByRole("radio", { name: "GPT-5", exact: true })).toBeChecked();
  } finally {
    await studio.dispose();
  }
});
