// Renaming, moving, archiving and bringing back sessions from the phone,
// from a row's ⋯ and a session's ⋯, with Undo where it can be undone.
import { expect, test, type Page } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

const sessions = (page: Page) => page.getByRole("list", { name: "Sessions" });
const row = (page: Page, title: string) => sessions(page).getByRole("listitem").filter({ has: page.getByText(title, { exact: true }) });
const notice = (page: Page) => page.getByRole("status", { name: "Notice" });

async function act(page: Page, title: string, action: string) {
  await sessions(page).getByRole("button", { name: `More actions: ${title}`, exact: true }).click();
  await page.getByRole("dialog", { name: `Actions for ${title}` }).getByRole("button", { name: action }).click();
}

test("rename_move_archive_with_undo_and_unarchive", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, studio);
    await page.goto(`/p/${pairId}/p-demo`);
    await expect(sessions(page).getByRole("listitem")).toHaveCount(50);

    await act(page, "Quiet task 3", "Rename");
    const sheet = page.getByRole("dialog", { name: "Actions for Quiet task 3" });
    await sheet.getByRole("textbox", { name: "Name" }).fill("Ship the quiet task");
    await page.screenshot({ path: test.info().outputPath("manage-rename.png") });
    await sheet.getByRole("button", { name: "Save" }).click();
    await expect(notice(page)).toContainText("Renamed");
    await expect(row(page, "Ship the quiet task")).toHaveCount(1);

    await act(page, "Quiet task 4", "Move to project");
    const move = page.getByRole("dialog", { name: "Actions for Quiet task 4" });
    await move.getByRole("radio", { name: "notes" }).check();
    await move.getByRole("button", { name: "Move" }).click();
    await expect(notice(page)).toContainText("Moved to notes");
    await expect(row(page, "Quiet task 4")).toHaveCount(0);
    await page.screenshot({ path: test.info().outputPath("manage-moved-undo.png") });
    await notice(page).getByRole("button", { name: "Undo" }).click();
    await expect(notice(page)).toContainText("Undone");
    await expect(row(page, "Quiet task 4")).toHaveCount(1);

    await act(page, "Quiet task 5", "Archive");
    await expect(notice(page)).toContainText("Archived");
    await expect(row(page, "Quiet task 5")).toHaveCount(0);
    await notice(page).getByRole("button", { name: "Undo" }).click();
    await expect(row(page, "Quiet task 5")).toHaveCount(1);

    await act(page, "Quiet task 6", "Archive");
    await expect(row(page, "Quiet task 6")).toHaveCount(0);
    await page.getByRole("switch", { name: "Archived" }).check();
    await expect(row(page, "Quiet task 6")).toContainText("Archived");
    await act(page, "Quiet task 6", "Unarchive");
    await expect(notice(page)).toContainText("Brought back");
    await expect(row(page, "Quiet task 6")).toHaveCount(0);
    await page.getByRole("switch", { name: "Archived" }).uncheck();
    await expect(row(page, "Quiet task 6")).toHaveCount(1);
  } finally {
    await studio.dispose();
  }
});

test("a_session_header_menu_archives_then_brings_it_back", async ({ page }) => {
  const studio = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, studio);
    await page.goto(`/s/${pairId}/sim-edit`);
    await page.getByRole("button", { name: "More actions: Fix the greeting" }).click();
    await page.getByRole("dialog", { name: "Actions for Fix the greeting" }).getByRole("button", { name: "Archive" }).click();
    await expect(notice(page)).toContainText("Archived");
    await page.getByRole("button", { name: "More actions: Fix the greeting" }).click();
    const sheet = page.getByRole("dialog", { name: "Actions for Fix the greeting" });
    await expect(sheet.getByRole("button", { name: "Rename" })).toHaveCount(0);
    await sheet.getByRole("button", { name: "Unarchive" }).click();
    await expect(notice(page)).toContainText("Brought back");
    await page.goto("/sessions");
    await expect(page.getByRole("list", { name: "Recent" })).toContainText("Fix the greeting");
  } finally {
    await studio.dispose();
  }
});
