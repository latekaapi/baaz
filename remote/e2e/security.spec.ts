// The security suite against the sim Mac and the local relay (spec §7.2
// items 1, 3, 4, 6). The test plays the attacker: a relay that reads and
// rewrites every frame (routeWebSocket), or a phone that holds the key and
// seals its own frames.
import { cpSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test, type Page, type WebSocketRoute } from "@playwright/test";
import { open as openFrame } from "../pwa/src/proto/seal";
import { decide, epochAt, filesUnder, found, KeyHolder, keySpellings, shownAsk, simFile, storedPairing } from "./support/attacker";
import { pairPhone, allowNotificationApprove } from "./support/phone";
import { deliver, notifications, registrationId, tapInWorker, workerActive } from "./support/push";
import { APP, READ_PAIRINGS, RELAY, Sim } from "./support/sim";

const CANARY = "CANARY-";

/** The demo fixtures with canaries in a file path and a diff line. */
function canaryFixtures(): string {
  const dir = mkdtempSync(join(tmpdir(), "baaz-e2e-canary-"));
  cpSync(process.env.BAAZ_FIXTURES!, dir, { recursive: true });
  for (const name of readdirSync(dir, { recursive: true })) {
    if (!name.endsWith(".jsonl")) continue;
    const path = join(dir, name);
    const text = readFileSync(path, "utf8");
    writeFileSync(path, text.replaceAll("greet.txt", `${CANARY}path.txt`).replaceAll("hello there", `${CANARY}diff hello there`));
  }
  return dir;
}

/** Records every frame between the page and the relay, both ways. */
async function tapRelay(page: Page): Promise<string[]> {
  const wire: string[] = [];
  await page.routeWebSocket(/127\.0\.0\.1:8788/, (ws: WebSocketRoute) => {
    const server = ws.connectToServer();
    ws.onMessage((m) => (wire.push(String(m)), server.send(m)));
    server.onMessage((m) => (wire.push(String(m)), ws.send(m)));
  });
  return wire;
}

test("relay_cannot_read_content", async ({ context, page }) => {
  await context.grantPermissions(["notifications"], { origin: APP });
  const fixtures = canaryFixtures();
  const tap = join(mkdtempSync(join(tmpdir(), "baaz-e2e-tap-")), "sim-wire.txt");
  const wire = await tapRelay(page);
  const sim = new Sim({ name: "Studio Mac", pair: "match", fixtures, tap });
  try {
    const pairId = await pairPhone(page, sim);
    // Content in every direction: a path and a diff line from the Mac, a
    // prompt and a title from the phone, and a reply.
    await page.goto(`/s/${pairId}/sim-edit/diff`);
    await page.getByRole("button", { name: new RegExp(`${CANARY}path\\.txt`) }).first().click();
    await expect(page.locator("pre.hunk", { hasText: `${CANARY}diff` })).not.toHaveCount(0);
    await page.goto("/new");
    await page.getByRole("radio", { name: "demo" }).check();
    await page.getByRole("radio", { name: "Codex" }).check();
    await page.getByRole("textbox", { name: "What should it do?" }).fill(`${CANARY}title and prompt`);
    await page.getByRole("button", { name: "Start" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText(`${CANARY}title and prompt`);
    await page.getByRole("textbox", { name: "Reply" }).fill(`${CANARY}reply`);
    await page.getByRole("button", { name: "Send" }).click();
    await page.goto("/");
    await expect(page.getByRole("main")).toContainText(`${CANARY}title`);
    // A notification's Approve: the worker's /cmd request and the Mac's answer, as the relay handles them.
    let cmdBytes = 0;
    await context.route("**/cmd", async (route) => {
      const sent = route.request().postData() ?? "";
      const response = await route.fetch();
      const answer = await response.text();
      wire.push(sent, answer);
      cmdBytes += sent.length + answer.length;
      await route.fulfill({ response });
    });
    await expect.poll(() => workerActive(page)).toBe("activated");
    const registration = await registrationId(context, page);
    await allowNotificationApprove(page);
    await page.goto(`/s/${pairId}/sim-approval`);
    const ask = await shownAsk(page);
    const mac_id = (await storedPairing(page, pairId)).mac_id;
    const push = {
      mac_id, pair_id: pairId, sid: "sim-approval", tag: "sim-approval", title: `${CANARY}push title`, body: `${CANARY}push body`,
      ask: { id: ask.id, kind: "approval", approve_choice: ask.once, deny_choice: ask.deny, detail: `${CANARY}command` },
    };
    await deliver(page, registration, push);
    // CDP's delivery (test plumbing) can drop a run's first push: delivered once more after 8 s.
    await expect.poll(() => notifications(page, "sim-approval"), { timeout: 8_000 }).toHaveLength(1).catch(() => deliver(page, registration, push));
    await expect.poll(() => notifications(page, "sim-approval"), { timeout: 15_000 }).toHaveLength(1);
    await tapInWorker(context, "sim-approval", "approve");
    await expect.poll(() => notifications(page, "sim-approval").then((n) => n[0]?.body), { timeout: 15_000 }).toBe("Approved");
    await sim.stop();
    expect(cmdBytes, "the tap saw the worker's /cmd request and answer").toBeGreaterThan(100);

    const mac = simFile(sim);
    const secrets = [...keySpellings(mac.pairs[0]!.k_pair), ...keySpellings(mac.identity)];
    const simWire = readFileSync(tap, "utf8");
    expect(wire.length, "the tap saw the phone's frames").toBeGreaterThan(10);
    expect(simWire.split("\n").length, "the tap saw the Mac's frames").toBeGreaterThan(10);
    const everyByte = new TextEncoder().encode([...wire, simWire].join("\n"));
    expect(found(everyByte, [CANARY, ...secrets]), "plaintext or a key on the wire").toEqual([]);
    // The relay stores the bearer's hash only, never the bearer.
    const { token } = await storedPairing(page, pairId);
    const stored = filesUnder(process.env.BAAZ_RELAY_STATE!);
    expect(stored.length, "the relay keeps its storage there").toBeGreaterThan(0);
    for (const file of stored) expect(found(file.bytes, [CANARY, token, ...secrets]), file.path).toEqual([]);
  } finally {
    await sim.dispose();
    rmSync(fixtures, { recursive: true, force: true });
  }
});

test("replayed_frames_rejected", async ({ page }) => {
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  let again: Sim | undefined;
  try {
    const pairId = await pairPhone(page, sim);
    await page.goto(`/s/${pairId}/sim-approval`);
    const ask = await shownAsk(page);
    const card = page.locator("section.ask[data-kind=approval]");
    const phone = await KeyHolder.of(sim, page, pairId);

    // An epoch older than the window keeps: dropped, the ask still waits.
    const old = await phone.frame(decide("c-old", "sim-approval", ask.id, ask.deny), epochAt(Date.now() - 25 * 3600_000), 1);
    expect((await phone.post(old)).status, "an old epoch is dropped").toBe(504);
    await expect(card).toBeVisible();

    // The real command is applied once.
    const epoch = epochAt(Date.now());
    const first = await phone.frame(decide("c-1", "sim-approval", ask.id, ask.once), epoch, 1);
    const applied = await phone.post(first);
    expect(applied.msg).toMatchObject({ t: "ack", cmd_id: "c-1" });
    await expect(card).toHaveCount(0);

    // The same frame again (same epoch and counter): dropped before the Mac reads it.
    expect((await phone.post(first)).status, "a replayed frame is dropped").toBe(504);
    // A fresh frame reusing the command id: the first answer again, nothing applied twice.
    const reused = await phone.frame(decide("c-1", "sim-approval", ask.id, ask.deny), epoch, 2);
    expect((await phone.post(reused)).msg).toMatchObject({ t: "ack", cmd_id: "c-1" });

    // After the Mac restarts (its sessions fresh, the ask waiting again), the frame is still old.
    await sim.stop();
    again = new Sim({ name: "Studio Mac", state: sim.state });
    await again.line("online");
    await page.goto(`/s/${pairId}/sim-approval`);
    await expect(card).toBeVisible();
    expect((await phone.post(first)).status, "a frame from before the restart is dropped").toBe(504);
    await page.reload();
    await expect(card).toBeVisible();
  } finally {
    await again?.dispose();
    await sim.dispose();
  }
});

type Tamper = ((m: Record<string, unknown>, up: boolean) => void) | null;

/** Changes one base64url character: other bytes, same length. */
const flip = (v: unknown) => {
  const s = String(v);
  return (s[0] === "A" ? "B" : "A") + s.slice(1);
};

test("wrong_emoji_pairing_aborts", async ({ page }) => {
  // The relay between phone and Mac on the pairing socket, rewriting as told.
  let tamper: Tamper = null;
  await page.routeWebSocket(/\/pair\//, (ws: WebSocketRoute) => {
    const server = ws.connectToServer();
    const pass = (m: unknown, up: boolean) => {
      const msg = JSON.parse(String(m)) as Record<string, unknown>;
      tamper?.(msg, up);
      (up ? server : ws).send(JSON.stringify(msg));
    };
    ws.onMessage((m) => pass(m, true));
    server.onMessage((m) => pass(m, false));
  });

  const cases: { name: string; answer: "match" | "mismatch"; tamper: Tamper; phoneSays: string; tapsMatch: boolean }[] = [
    { name: "the Mac taps They don't match", answer: "mismatch", tamper: null, phoneSays: "The Mac stopped pairing", tapsMatch: false },
    { name: "the phone's p4 confirmation is wrong", answer: "match", tamper: (m, up) => up && m.t === "p4" && (m.mac = flip(m.mac)), phoneSays: "Nothing was saved", tapsMatch: true },
    { name: "the relay swaps eP after the commit", answer: "match", tamper: (m, up) => up && m.t === "p3" && (m.e_pub = flip(m.e_pub)), phoneSays: "Nothing was saved", tapsMatch: false },
    { name: "the relay substitutes the Mac's p2 signature", answer: "match", tamper: (m, up) => !up && m.t === "p2" && (m.sig = flip(m.sig)), phoneSays: "This code isn't from the Mac it names", tapsMatch: false },
  ];
  for (const c of cases) {
    await test.step(c.name, async () => {
      tamper = c.tamper;
      const sim = new Sim({ name: "Studio Mac", pair: c.answer });
      try {
        await sim.line("online");
        const link = await sim.line("pair ");
        await page.goto(link);
        await page.getByRole("button", { name: "Pair", exact: true }).click();
        if (c.tapsMatch) await page.getByRole("button", { name: "They match" }).click();
        await expect(page.getByRole("alert")).toContainText(c.phoneSays);
        await sim.line("pair_failed");
        expect(simFile(sim).pairs, "nothing kept on the Mac").toEqual([]);
        expect(await page.evaluate(READ_PAIRINGS), "nothing kept on the phone").toEqual([]);
        // The slot is closed: the same link no longer reaches the Mac.
        tamper = null;
        await page.goto(link);
        await page.getByRole("button", { name: "Pair", exact: true }).click();
        await expect(page.getByRole("alert")).toBeVisible();
        await expect(page.getByRole("list", { name: "Pairing emoji" })).toHaveCount(0);
      } finally {
        await sim.dispose();
      }
    });
  }
});

test("stale_and_absent_commands", async ({ page }) => {
  test.setTimeout(150_000);
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  let again: Sim | undefined;
  try {
    const pairId = await pairPhone(page, sim);
    await page.goto(`/s/${pairId}/sim-approval`);
    const ask = await shownAsk(page);
    const card = page.locator("section.ask[data-kind=approval]");
    const phone = await KeyHolder.of(sim, page, pairId);

    // Issued 11 minutes ago: refused as stale, nothing applied.
    const stale = await phone.frame(decide("c-stale", "sim-approval", ask.id, ask.once, Date.now() - 11 * 60_000), epochAt(Date.now()), 1);
    expect((await phone.post(stale)).msg).toMatchObject({ t: "error", cmd_id: "c-stale", code: "stale_command" });
    await expect(card).toBeVisible();

    // A command sent while the Mac is away is not delivered once 60 s have passed.
    // The test's socket stands in for the phone, so the app leaves the page:
    // the relay keeps one socket per pairing.
    const asleep = page.getByRole("status").filter({ hasText: "asleep" });
    const away = async (mac: Sim, msg: Record<string, unknown>, ctr: number, wait: number) => {
      await mac.stop();
      // Sent only once the relay knows the Mac is gone, so the relay holds it.
      await expect(asleep).toBeVisible();
      await page.goto("about:blank");
      const socket = new WebSocket(`${RELAY}/v1/m/${phone.macId}/phone/${pairId}`, ["baaz-relay.1", `bearer.${phone.token}`]);
      await new Promise((resolve, reject) => ((socket.onopen = resolve), (socket.onerror = reject)));
      socket.send(await phone.frame(msg, epoch, ctr));
      await new Promise((r) => setTimeout(r, wait));
      const back = new Sim({ name: "Studio Mac", state: sim.state });
      await back.line("online");
      await new Promise((r) => setTimeout(r, 2_000));
      socket.close();
      await page.goto(`/s/${pairId}/sim-approval`);
      return back;
    };
    // Asks the Mac itself (the page may show its cached copy first): a fresh
    // decide is answered ack while the ask waits, ask_settled once it was answered.
    const probe = async (id: string) =>
      (await phone.post(await phone.frame(decide(id, "sim-approval", ask.id, ask.deny), epochAt(Date.now()), 1))).msg;
    const epoch = epochAt(Date.now());
    again = await away(sim, decide("c-away", "sim-approval", ask.id, ask.once), 1, 61_000);
    expect(await probe("probe-1"), "the old command was not applied").toMatchObject({ t: "ack", cmd_id: "probe-1" });

    // The method works: one held under a minute is applied.
    const third = await away(again, decide("c-soon", "sim-approval", ask.id, ask.once), 2, 0);
    try {
      expect(await probe("probe-2"), "a command held under a minute is applied").toMatchObject({ t: "error", code: "ask_settled" });
    } finally {
      await third.dispose();
    }
  } finally {
    await again?.dispose();
    await sim.dispose();
  }
});

test("replayed_mac_frames_dropped_after_reload", async ({ page }) => {
  // The relay keeps what the Mac sent, and after a reload hands an old list back instead of the Mac.
  let mode: "pass" | "replay" = "pass";
  const fromMac: string[] = [];
  let old = "";
  await page.routeWebSocket(/\/phone\//, (ws: WebSocketRoute) => {
    if (mode === "replay") {
      ws.send(old);
      return;
    }
    const server = ws.connectToServer();
    server.onMessage((m) => (fromMac.push(String(m)), ws.send(m)));
  });
  const sim = new Sim({ name: "Studio Mac", pair: "match" });
  try {
    const pairId = await pairPhone(page, sim);
    const phone = await KeyHolder.of(sim, page, pairId);
    await page.goto("/new");
    await page.getByRole("radio", { name: "demo" }).check();
    await page.getByRole("radio", { name: "Codex" }).check();
    await page.getByRole("textbox", { name: "What should it do?" }).fill("A fresh row");
    await page.getByRole("button", { name: "Start" }).click();
    await page.goto("/");
    await expect(page.getByRole("main")).toContainText("A fresh row");
    // The first list snapshot: from before the new session.
    for (const frame of fromMac) {
      const opened = await openFrame(phone.keys, "m2p", frame);
      if (opened.ok && (JSON.parse(new TextDecoder().decode(opened.plain)) as { t: string }).t === "list_snapshot") {
        old = frame;
        break;
      }
    }
    expect(old, "a list snapshot went by").not.toBe("");
    mode = "replay";
    await page.reload();
    await new Promise((r) => setTimeout(r, 1500));
    await expect(page.getByRole("main"), "the old list was refused").toContainText("A fresh row");
  } finally {
    await sim.dispose();
  }
});

test("the_app_runs_only_its_own_code", async ({ page }) => {
  // A content security policy: injected inline script never runs, while the
  // app itself still works. (Playwright's own evaluate is exempt from the
  // policy, so eval cannot be checked from here.)
  await page.goto("/");
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
  const ran = await page.evaluate(() => {
    const said: string[] = [];
    const s = document.createElement("script");
    s.textContent = "window.__injected = true";
    document.head.append(s);
    if ((window as unknown as { __injected?: boolean }).__injected) said.push("inline");
    return said;
  });
  expect(ran, "nothing injected ran").toEqual([]);
});
