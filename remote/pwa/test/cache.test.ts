// What the phone keeps for reading offline: only sessions the person
// opened, the thirty most recent, writes that run together lose nothing,
// and every value sealed under its own pairing's key.
import "fake-indexeddb/auto";
import { describe, expect, it } from "vitest";
import { cachedBrowse, cachedList, cachedSession, dropPlaintext, forgetPair, keepBrowse, keepList, keepSession, markOpened, BROWSE_KEPT, SESSIONS_KEPT } from "../src/cache";
import { hkdfBase, randomBytes } from "../src/proto/crypto";
import { cacheKeys, readCache, writeCache, type Pairing } from "../src/store";
import type { ListState, SessState } from "../src/streams";

const state = (n: number) => ({ epoch: 1, sseq: n, missing: 0, turns: [{ id: "t", text: `CANARY-turn-${n}` }] }) as unknown as SessState;
const pairing = async (id: string): Promise<Pairing> => ({ pair_id: id, mac_id: "m", mac_name: "Mac", relay: "ws://r", token: "t", base: await hkdfBase(randomBytes(32)), paired_at: 0 });

describe("offline cache", () => {
  it("keeps only sessions the person opened", async () => {
    const p = await pairing("p");
    await keepSession(p, "inline-only", state(1));
    expect(await cachedSession(p, "inline-only")).toBeUndefined();
    await markOpened("p", "opened");
    await keepSession(p, "opened", state(2));
    expect(await cachedSession(p, "opened")).toEqual(state(2));
  });

  it("opened together, every one is remembered, up to thirty", async () => {
    const q = await pairing("q");
    await Promise.all(Array.from({ length: SESSIONS_KEPT + 3 }, (_, i) => markOpened("q", `s${i}`).then(() => keepSession(q, `s${i}`, state(i)))));
    const recent = ((await readCache<string[]>("recent")) ?? []).filter((k) => k.startsWith("sess:q:"));
    expect(recent).toHaveLength(SESSIONS_KEPT);
    expect(await cachedSession(q, "s0"), "the oldest went").toBeUndefined();
    expect(await cachedSession(q, `s${SESSIONS_KEPT + 2}`)).toEqual(state(SESSIONS_KEPT + 2));
  });

  it("stores sealed bytes, never the JSON, readable only with its own pairing's key", async () => {
    const a = await pairing("a");
    await markOpened("a", "s1");
    await keepSession(a, "s1", state(7));
    await keepList(a, { epoch: 1, seq: 1, rows: [{ title: "CANARY-title" }], projects: [], providers: [] } as unknown as ListState);
    for (const slot of ["sess:a:s1", "list:a"]) {
      const raw = await readCache<{ sealed: number; ct: Uint8Array }>(slot);
      expect(raw?.sealed).toBe(1);
      const bytes = new TextDecoder("latin1").decode(raw!.ct);
      expect(bytes).not.toContain("CANARY");
      expect(bytes).not.toMatch(/"(epoch|rows|turns)"/);
    }
    // Another pairing's key opens nothing; a value moved to another slot opens nothing.
    const imposter = { ...(await pairing("a")) };
    expect(await cachedSession(imposter, "s1")).toBeUndefined();
    await writeCache("sess:a:s2", await readCache("sess:a:s1"));
    expect(await cachedSession(a, "s2")).toBeUndefined();
    expect(await cachedSession(a, "s1")).toEqual(state(7));
  });

  it("drops an older app's plaintext, and everything of a pairing when it goes", async () => {
    const b = await pairing("b");
    await writeCache("sess:b:old", state(1));
    await writeCache("list:b", { rows: [] });
    await markOpened("b", "kept");
    await keepSession(b, "kept", state(3));
    expect(await dropPlaintext()).toBeGreaterThanOrEqual(2);
    expect(await readCache("sess:b:old")).toBeUndefined();
    expect(await cachedSession(b, "kept")).toEqual(state(3));
    await keepBrowse(b, { project_id: "x" }, { rows: [] });
    await forgetPair("b");
    expect((await cacheKeys()).filter((k) => k.includes(":b"))).toEqual([]);
  });

  it("a write still on its way when the pairing goes leaves nothing behind", async () => {
    const d = await pairing("d");
    await markOpened("d", "s");
    // Each kind on its own: nothing queued ahead of the wipe to hide the race.
    for (const write of [() => keepList(d, { rows: [] } as unknown as ListState), () => keepSession(d, "s", state(1)), () => keepBrowse(d, { project_id: "x" }, { rows: [] })]) {
      await markOpened("d", "s");
      await Promise.all([write(), forgetPair("d")]);
      expect((await cacheKeys()).filter((k) => k.includes(":d"))).toEqual([]);
    }
  });

  it("keeps a Mac's last five project pages", async () => {
    const c = await pairing("c");
    for (let i = 0; i < BROWSE_KEPT + 2; i++) await keepBrowse(c, { project_id: `p${i}` }, { n: i });
    expect(await cachedBrowse(c, { project_id: "p0" })).toBeUndefined();
    expect(await cachedBrowse(c, { project_id: `p${BROWSE_KEPT + 1}` })).toEqual({ n: BROWSE_KEPT + 1 });
    expect(await cachedList(c)).toBeUndefined();
  });
});
