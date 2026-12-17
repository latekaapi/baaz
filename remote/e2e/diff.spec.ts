// A session's changes on the phone, from the sim's edit fixture.
import { expect, test } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

test("diff_shows_hunks", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, sim);
    await page.goto(`/s/${pairId}/sim-edit`);
    await page.getByRole("button", { name: "Changes" }).click();
    await expect(page).toHaveURL(/\/sim-edit\/diff$/);
    const files = page.getByRole("list", { name: "Changed files" });
    const file = files.getByRole("button", { name: /greet\.txt/ });
    await expect(file).toContainText("+");
    await file.click();
    await expect(file).toHaveAttribute("aria-expanded", "true");
    // The file was written, then edited: the edit's hunk swaps the first line.
    await expect(files.locator("pre.hunk")).toHaveCount(2);
    await expect(files.locator(".dl-add", { hasText: "hello there" })).toHaveCount(1);
    await expect(files.locator(".dl-del", { hasText: "hi there" })).toHaveCount(1);
    await page.screenshot({ path: test.info().outputPath("diff.png"), fullPage: true });
    // Read-only: there is nothing to type into or apply.
    await expect(page.getByRole("textbox")).toHaveCount(0);
  } finally {
    await sim.dispose();
  }
});

test("changes_opened_directly_wait_for_the_socket", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, sim);
    // A slow relay: the phone's socket reports open 1.5 s after the screen first renders.
    await page.addInitScript(() => {
      const Native = WebSocket;
      const state = Object.getOwnPropertyDescriptor(Native.prototype, "readyState")!.get!;
      class Slow extends Native {
        constructor(url: string | URL, protocols?: string | string[]) {
          super(url, protocols);
          if (!String(url).includes("/phone/")) return;
          let opened = false;
          let handler: ((e: Event) => void) | null = null;
          Object.defineProperty(this, "onopen", { get: () => handler, set: (h: (e: Event) => void) => (handler = h) });
          Object.defineProperty(this, "readyState", { get: () => (opened ? state.call(this) : Native.CONNECTING) });
          super.addEventListener("open", (e) =>
            setTimeout(() => {
              opened = true;
              handler?.call(this, e);
            }, 1500),
          );
        }
      }
      window.WebSocket = Slow;
    });
    await page.goto(`/s/${pairId}/sim-edit/diff`);
    await expect(page.getByRole("list", { name: "Changed files" }).getByRole("button", { name: /greet\.txt/ })).toBeVisible({ timeout: 10_000 });
    await expect(page.getByText("Your Mac is offline.")).toHaveCount(0);
  } finally {
    await sim.dispose();
  }
});
