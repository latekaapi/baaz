// The phone's steps the journeys share.
import { expect, type Page } from "@playwright/test";
import type { Sim } from "./sim";

/** Opens the sim's pairing link and presses Pair. */
export async function openLink(page: Page, sim: Sim): Promise<void> {
  await sim.line("online");
  const link = await sim.line("pair ");
  await page.goto(link);
  // The slot token leaves the address bar as soon as it is read.
  await expect(page).toHaveURL(/\/pair$/);
  await page.getByRole("button", { name: "Pair", exact: true }).click();
}

/** Pairs the phone with a sim started with `pair: "match"`; returns the pair id. */
export async function pairPhone(page: Page, sim: Sim): Promise<string> {
  await openLink(page, sim);
  await page.getByRole("button", { name: "They match" }).click();
  await expect(page.getByRole("status")).toContainText("Paired with");
  return sim.line("paired ");
}

/** Turns on "Approve from notifications" (off on a fresh phone). */
export async function allowNotificationApprove(page: Page): Promise<void> {
  await page.goto("/macs");
  const setting = page.getByRole("switch", { name: "Approve from notifications" });
  await setting.check();
  await expect(setting).toBeChecked();
  await expect(setting).toBeEnabled();
}
