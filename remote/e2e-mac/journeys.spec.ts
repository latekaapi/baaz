// The phone against the real Baaz, as a person would use it (J1–J7): one
// Baaz on scratch state, seeded with two projects, a 400-turn stored
// session and an archived one; its agent is the stand-in replaying
// recorded fixtures, so no real CLI runs and no turn is spent. The Mac's
// side of each journey is read from its own session list and from what
// the stand-in was sent.
import { devices, expect, test, type BrowserContext, type Page } from "@playwright/test";
import { APP, RealMac } from "./support/baaz";

test.describe.configure({ mode: "serial" });

let mac: RealMac;
let context: BrowserContext;
let page: Page;
let pairId = "";

const shot = (name: string) => page.screenshot({ path: test.info().outputPath(`${name}.png`) });
const sessions = () => page.getByRole("list", { name: "Sessions" });
const transcript = () => page.getByRole("list", { name: "Transcript" });
const row = (title: string) => sessions().getByRole("listitem").filter({ has: page.getByText(title, { exact: true }) });

/** Pairs the phone with the real Mac: the link it opened, the four emoji matched on both. */
async function pair(): Promise<string> {
  const link = await mac.pairingLink();
  await page.goto(link);
  await expect(page).toHaveURL(/\/pair$/);
  await page.getByRole("button", { name: "Pair", exact: true }).click();
  await expect(page.getByRole("button", { name: "They match" })).toBeVisible();
  // The Mac shows the same four once the phone has; it confirms, then the phone.
  await mac.step("wait:1500");
  await mac.step("devices:confirm");
  await page.getByRole("button", { name: "They match" }).click();
  await expect(page.getByRole("status")).toContainText("Paired with");
  return page.evaluate(
    () =>
      new Promise<string>((resolve, reject) => {
        const req = indexedDB.open("baaz", 1);
        req.onerror = () => reject(req.error);
        req.onsuccess = () => {
          const all = req.result.transaction("pairs").objectStore("pairs").getAllKeys();
          all.onsuccess = () => {
            req.result.close();
            resolve(String(all.result[all.result.length - 1]));
          };
        };
      }),
  );
}

/** The phone's cache slots for a pairing. */
const cacheSlots = (id: string) =>
  page.evaluate(
    (id) =>
      new Promise<string[]>((resolve, reject) => {
        const req = indexedDB.open("baaz", 1);
        req.onerror = () => reject(req.error);
        req.onsuccess = () => {
          const keys = req.result.transaction("cache").objectStore("cache").getAllKeys();
          keys.onsuccess = () => {
            req.result.close();
            resolve((keys.result as string[]).filter((k) => String(k).includes(`:${id}`)));
          };
        };
      }),
    id,
  );

test.beforeAll(async ({ browser }) => {
  // J2's new session plays the plain reply, J3's an approval, J4's the plain one again.
  mac = new RealMac(["basic.jsonl", "approval.jsonl", "basic.jsonl"]);
  await mac.start();
  context = await browser.newContext({ ...devices["Pixel 7"], baseURL: APP });
  page = await context.newPage();
});

test.afterAll(async () => {
  await context?.close();
  await mac?.dispose("test-results-mac/logs");
});

test("harness: pairs, lists the seeded projects, reaches no real CLI", async () => {
  pairId = await pair();
  const rows = await mac.sessions();
  expect(rows.map((r) => r.id).sort()).toEqual([mac.seeded.long, mac.seeded.archived, mac.seeded.beta].sort());
  expect(rows.find((r) => r.id === mac.seeded.archived)?.archived).toBe(true);
  // It never took focus from whatever the person had in front.
  expect(RealMac.frontmost()).not.toMatch(/baaz/i);
  // Baaz ran on the stand-ins only: their frames log is the only agent traffic.
  expect(mac.text()).not.toMatch(/codex-cli|claude-code\/\d|muse \d+\.\d+\.\d+ starting/);
});

test("J1: find a project, open the long stored session, read back three pages", async () => {
  await page.goto("/sessions");
  await page.getByRole("list", { name: "Projects" }).getByRole("button", { name: /^phone-alpha/ }).click();
  await sessions().getByRole("button", { name: /^Read the whole history/ }).click();
  const turns = transcript().getByRole("listitem");
  await expect(turns.last()).toContainText("Turn 399 of Read the whole history");
  await expect(transcript()).toHaveAttribute("data-first", "370");
  await shot("J1-opened");
  for (const first of ["340", "310", "280"]) {
    await page.evaluate(() => window.scrollTo({ top: 0 }));
    await expect(transcript()).toHaveAttribute("data-first", first);
  }
  await expect(transcript().getByText("Turn 280 of Read the whole history", { exact: true })).toHaveCount(1);
  await shot("J1-three-pages-back");
});

test("J2: start a session, send, and watch the reply stream in", async () => {
  await page.goto(`/new?mac=${encodeURIComponent(pairId)}&project=${encodeURIComponent(mac.seeded.projects[0])}`);
  await page.getByRole("radio", { name: "Codex" }).check();
  await page.getByRole("textbox", { name: "What should it do?" }).fill("Reply with exactly the word READY. Do not use any tools.");
  await page.getByRole("button", { name: "Start" }).click();
  // The agent's own reply, not the prompt that asked for it.
  await expect(transcript().getByText("READY", { exact: true })).toBeVisible({ timeout: 60_000 });
  await shot("J2-reply");
  expect(mac.agentFrames()).toContain("thread/start");
});

test("J3: the agent asks to run a command; it is approved on the phone", async () => {
  await page.goto(`/new?mac=${encodeURIComponent(pairId)}&project=${encodeURIComponent(mac.seeded.projects[0])}`);
  await page.getByRole("radio", { name: "Codex" }).check();
  await page.getByRole("group", { name: "Permissions" }).getByRole("radio", { name: "Ask" }).check();
  await page.getByRole("textbox", { name: "What should it do?" }).fill("Run the tests");
  await page.getByRole("button", { name: "Start" }).click();
  const card = page.locator('section.ask[data-kind="approval"]');
  await expect(card).toBeVisible({ timeout: 60_000 });
  await shot("J3-approval");
  // Baaz opened it as asked: Ask is Codex's "untrusted" approval policy.
  expect(mac.threadStarts().at(-1)?.approvalPolicy).toBe("untrusted");
  await card.locator('button[data-answer="once"]').click();
  await expect(card).toHaveCount(0, { timeout: 30_000 });
  // The Mac answered the agent: the decision went down the stand-in's pipe.
  await expect.poll(() => /"decision"/.test(mac.agentFrames()), { timeout: 30_000 }).toBe(true);
  await shot("J3-approved");
});

test("J4: a new session in the second project with a chosen model and permissions", async () => {
  await page.goto(`/new?mac=${encodeURIComponent(pairId)}`);
  await page.getByRole("radio", { name: "phone-beta" }).check();
  await page.getByRole("radio", { name: "Codex" }).check();
  const models = page.getByRole("group", { name: "Model" }).getByRole("radio");
  const model = models.last();
  await expect(models).not.toHaveCount(0);
  const label = (await model.evaluate((el) => (el as HTMLInputElement).labels?.[0]?.textContent ?? "")).trim();
  expect(label).not.toBe("");
  const modelId = await model.getAttribute("value");
  expect(modelId, "a model, not Default").toBeTruthy();
  await expect(page.getByRole("group", { name: "Effort" }).getByRole("radio").first()).toBeVisible();
  await model.check();
  await page.getByRole("group", { name: "Permissions" }).getByRole("radio", { name: "Read-only" }).check();
  await page.getByRole("textbox", { name: "What should it do?" }).fill("Reply with exactly the word READY. Do not use any tools.");
  await shot("J4-choices");
  await page.getByRole("button", { name: "Start" }).click();
  // The settings line names the chosen model. (Its mode is the stand-in's
  // recorded answer, which says "Auto" whatever was asked: what Baaz asked
  // for is checked on the wire below.)
  await expect(page.getByRole("button", { name: /^Session settings:/ })).toContainText(label, { timeout: 60_000 });
  // Baaz opened it in the second project, read-only, on the chosen model.
  const opened = mac.threadStarts().at(-1);
  expect(opened?.cwd).toMatch(/phone-beta$/);
  expect(opened?.sandbox).toBe("read-only");
  expect(opened?.model).toBe(modelId);
  const rows = await mac.sessions();
  const started = rows.filter((r) => r.project_id === mac.seeded.projects[1] && r.id !== mac.seeded.beta);
  expect(started, JSON.stringify(rows)).toHaveLength(1);
  await page.goto(`/p/${pairId}/${encodeURIComponent(mac.seeded.projects[1])}`);
  await expect(sessions().getByRole("listitem")).toHaveCount(2);
  await shot("J4-in-project");
});

test("J5: rename, move and archive on the phone; the Mac's list shows each", async () => {
  const act = async (title: string, action: string) => {
    await sessions().getByRole("button", { name: `More actions: ${title}`, exact: true }).click();
    await page.getByRole("dialog", { name: `Actions for ${title}` }).getByRole("button", { name: action }).click();
  };
  await page.goto(`/p/${pairId}/${encodeURIComponent(mac.seeded.projects[1])}`);
  await act("Tidy the beta notes", "Rename");
  const sheet = page.getByRole("dialog", { name: "Actions for Tidy the beta notes" });
  await sheet.getByRole("textbox", { name: "Name" }).fill("Tidied on the phone");
  await sheet.getByRole("button", { name: "Save" }).click();
  await expect(row("Tidied on the phone")).toHaveCount(1);
  await expect.poll(async () => (await mac.sessions()).find((r) => r.id === mac.seeded.beta)?.title).toBe("Tidied on the phone");

  await act("Tidied on the phone", "Move to project");
  const move = page.getByRole("dialog", { name: "Actions for Tidied on the phone" });
  await move.getByRole("radio", { name: "phone-alpha" }).check();
  await move.getByRole("button", { name: "Move" }).click();
  await expect.poll(async () => (await mac.sessions()).find((r) => r.id === mac.seeded.beta)?.project_id).toBe(mac.seeded.projects[0]);

  await page.goto(`/p/${pairId}/${encodeURIComponent(mac.seeded.projects[0])}`);
  await act("Tidied on the phone", "Archive");
  await expect.poll(async () => (await mac.sessions()).find((r) => r.id === mac.seeded.beta)?.archived).toBe(true);
  await shot("J5-archived");
});

test("J6: Baaz quits — the phone reads its saved copy, marked; relaunched, it heals", async () => {
  await page.goto(`/s/${pairId}/${mac.seeded.long}`);
  await expect(transcript()).toContainText("Turn 399 of Read the whole history");
  await mac.stop();
  await page.goto(`/s/${pairId}/${mac.seeded.long}`);
  await expect(page.getByRole("status").first()).toContainText(/Asleep · saved copy|Can't reach/, { timeout: 60_000 });
  await expect(transcript()).toContainText("Turn 399 of Read the whole history");
  await expect(page.getByRole("textbox", { name: "Reply" })).toBeDisabled();
  await shot("J6-asleep");
  await mac.start();
  await expect(page.getByRole("textbox", { name: "Reply" })).toBeEnabled({ timeout: 60_000 });
  await expect(page.getByRole("status").filter({ hasText: "saved copy" })).toHaveCount(0);
  await shot("J6-healed");
});

test("J7: the Mac removes the phone; pairing again starts from an empty cache", async () => {
  await page.goto("/sessions");
  await expect.poll(() => cacheSlots(pairId).then((s) => s.length)).toBeGreaterThan(0);
  const old = pairId;
  await mac.step("devices:remove");
  await expect.poll(() => cacheSlots(old).then((s) => s.length), { timeout: 30_000 }).toBe(0);
  await shot("J7-removed");
  pairId = await pair();
  expect(pairId).not.toBe(old);
  expect(await cacheSlots(old)).toEqual([]);
  await page.goto("/sessions");
  await expect(page.getByRole("list", { name: "Recent" }).getByRole("listitem").first()).toBeVisible();
  await shot("J7-paired-again");
});
