// The app meets Chrome's install criteria: a valid manifest with icons, and
// a service worker that controls the page and serves the shell offline.
// Install needs a normal (not incognito) profile, so this test runs in a
// persistent one of its own under test-results.
import { chromium, devices, expect, test } from "@playwright/test";

test("installable", async ({ baseURL }) => {
  const { defaultBrowserType: _, ...pixel } = devices["Pixel 7"];
  const context = await chromium.launchPersistentContext(test.info().outputPath("profile"), { ...pixel, channel: "chrome", headless: true, baseURL });
  try {
    const page = context.pages()[0] ?? (await context.newPage());
    await page.goto("/");
    await expect(page.getByRole("heading", { name: "Inbox" })).toBeVisible();
    await page.evaluate(() => navigator.serviceWorker.ready);
    await page.reload();
    expect(await page.evaluate(() => navigator.serviceWorker.controller !== null)).toBe(true);

    const cdp = await context.newCDPSession(page);
    const { installabilityErrors } = (await cdp.send("Page.getInstallabilityErrors")) as { installabilityErrors: unknown[] };
    expect(installabilityErrors).toEqual([]);
    const manifest = (await cdp.send("Page.getAppManifest")) as { errors: unknown[] };
    expect(manifest.errors).toEqual([]);

    // Offline, the shell still opens from the precache.
    await context.setOffline(true);
    await page.reload();
    await expect(page.getByRole("heading", { name: "Inbox" })).toBeVisible();
    await context.setOffline(false);
    await page.screenshot({ path: test.info().outputPath("macs.png") });
  } finally {
    await context.close();
  }
});
