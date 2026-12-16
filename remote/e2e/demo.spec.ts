// The demo Mac: a phone pairs with it and reads its sessions; a reply is
// answered from the script, and the next phone can pair at once.
import { expect, test } from "@playwright/test";
import { pairPhone } from "./support/phone";
import { Sim } from "./support/sim";

test("demo_mac_serves_its_sessions", async ({ page }, info) => {
  const sim = new Sim({ demo: true });
  try {
    await expect(sim.line("demo:")).resolves.toContain("no turn ever runs");
    await pairPhone(page, sim);
    await page.goto("/");
    const main = page.getByRole("main");
    await expect(main).toContainText("Demo Mac");
    await expect(main).toContainText("Fix the greeting");
    await page.screenshot({ path: info.outputPath("demo-inbox.png") });
    await expect(sim.line("pair "), "a new link for the next phone").resolves.toMatch(/\/pair#v1\./);
  } finally {
    await sim.dispose();
  }
});
