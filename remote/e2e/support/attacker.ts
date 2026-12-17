// What a test needs to act as the relay or as a phone holding the key:
// K_pair from the sim's state file (a sim keeps it there; a Mac keeps it
// in the Keychain), and sealed frames it builds, posts and opens itself.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { expect, type Page } from "@playwright/test";
import { frameKeys, open, seal, type FrameKeys } from "../../pwa/src/proto/seal";
import type { Sim } from "./sim";

export const RELAY_HTTP = "http://127.0.0.1:8788";

interface SimFile {
  identity: string;
  pairs: { pair_id: string; k_pair: string }[];
}

export const simFile = (sim: Sim): SimFile => JSON.parse(readFileSync(join(sim.state, "sim-mac.json"), "utf8")) as SimFile;

export const unhex = (hex: string) => new Uint8Array(hex.match(/../g)!.map((b) => parseInt(b, 16)));

/** A sender epoch at `ms` (unix ms ‖ 16 random bits), as frames carry it. */
export const epochAt = (ms: number) => ((BigInt(ms) << 16n) | BigInt(Math.floor(Math.random() * 65536))).toString();

/** The pairing as the phone stored it (its bearer, the Mac id). */
export async function storedPairing(page: Page, pairId: string): Promise<{ mac_id: string; token: string }> {
  return page.evaluate(async (pid) => {
    const db = await new Promise<IDBDatabase>((res) => {
      const r = indexedDB.open("baaz", 1);
      r.onsuccess = () => res(r.result);
    });
    const p = await new Promise<{ mac_id: string; token: string }>((res) => {
      const g = db.transaction("pairs").objectStore("pairs").get(pid);
      g.onsuccess = () => res(g.result as { mac_id: string; token: string });
    });
    db.close();
    return { mac_id: p.mac_id, token: p.token };
  }, pairId);
}

export interface Reply {
  status: number;
  msg?: Record<string, unknown>;
}

/** A phone that holds K_pair: it seals commands itself and posts them to the relay's /cmd. */
export class KeyHolder {
  private constructor(
    readonly keys: FrameKeys,
    readonly pairId: string,
    readonly macId: string,
    readonly token: string,
  ) {}

  static async of(sim: Sim, page: Page, pairId: string): Promise<KeyHolder> {
    const pair = simFile(sim).pairs.find((p) => p.pair_id === pairId)!;
    const stored = await storedPairing(page, pairId);
    return new KeyHolder(await frameKeys(unhex(pair.k_pair), pairId), pairId, stored.mac_id, stored.token);
  }

  frame(msg: Record<string, unknown>, epoch: string, ctr: number): Promise<string> {
    return seal(this.keys, "p2m", epoch, ctr, new TextEncoder().encode(JSON.stringify(msg)));
  }

  async post(frame: string): Promise<Reply> {
    const r = await fetch(`${RELAY_HTTP}/v1/m/${this.macId}/phone/${this.pairId}/cmd`, {
      method: "POST",
      headers: { Authorization: `Bearer ${this.token}`, "Content-Type": "application/json" },
      body: frame,
    });
    if (r.status !== 200) return { status: r.status };
    const opened = await open(this.keys, "m2p", await r.text());
    expect(opened.ok, "the Mac's reply opens with K_pair").toBe(true);
    return { status: 200, msg: JSON.parse(new TextDecoder().decode((opened as { plain: Uint8Array }).plain)) as Record<string, unknown> };
  }
}

/** A decide command for `ask` with `choice`. */
export const decide = (cmdId: string, sid: string, askId: string, choice: string, issuedAt = Date.now()) => ({
  t: "cmd",
  cmd_id: cmdId,
  issued_at: issuedAt,
  op: "decide",
  sid,
  ask_id: askId,
  choice,
});

/** The ask a session view shows, as its card's attributes give it. */
export async function shownAsk(page: Page): Promise<{ id: string; once: string; deny: string }> {
  const card = page.locator("section.ask[data-kind=approval]");
  return {
    id: (await card.getAttribute("data-ask"))!,
    once: (await card.locator("[data-answer=once]").getAttribute("data-choice"))!,
    deny: (await card.locator("[data-answer=deny]").getAttribute("data-choice"))!,
  };
}

/** Every file under `dir`, as bytes. */
export function filesUnder(dir: string): { path: string; bytes: Uint8Array }[] {
  const out: { path: string; bytes: Uint8Array }[] = [];
  for (const name of readdirSync(dir, { recursive: true })) {
    const path = join(dir, name);
    if (statSync(path).isFile()) out.push({ path, bytes: readFileSync(path) });
  }
  return out;
}

/** Which of `needles` appear in `bytes`, as ASCII/UTF-8 or as UTF-16. */
export function found(bytes: Uint8Array, needles: string[]): string[] {
  const latin = new TextDecoder("latin1").decode(bytes);
  const wide = new TextDecoder("utf-16le").decode(bytes);
  const wideOdd = new TextDecoder("utf-16le").decode(bytes.subarray(1));
  return needles.filter((n) => latin.includes(n) || wide.includes(n) || wideOdd.includes(n));
}

/** K_pair as hex, base64 and base64url: how it would show if it leaked. */
export function keySpellings(hex: string): string[] {
  const bytes = unhex(hex);
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  const b64 = btoa(bin);
  // A long piece of each is enough to recognise the key.
  return [hex, hex.toUpperCase(), b64.slice(0, 40), b64.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "").slice(0, 40)];
}
