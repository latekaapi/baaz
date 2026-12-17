// What the phone keeps for reading offline: only sessions the person
// opened, the ten most recent, and writes that run together lose nothing.
import "fake-indexeddb/auto";
import { describe, expect, it } from "vitest";
import { cachedSession, keepSession, markOpened, SESSIONS_KEPT } from "../src/cache";
import { readCache } from "../src/store";
import type { SessState } from "../src/streams";

const state = (n: number) => ({ epoch: 1, sseq: n, missing: 0 }) as unknown as SessState;

describe("offline cache", () => {
  it("keeps only sessions the person opened", async () => {
    await keepSession("p", "inline-only", state(1));
    expect(await cachedSession("p", "inline-only")).toBeUndefined();
    await markOpened("p", "opened");
    await keepSession("p", "opened", state(2));
    expect(await cachedSession("p", "opened")).toEqual(state(2));
  });

  it("opened together, every one is remembered, up to ten", async () => {
    await Promise.all(Array.from({ length: SESSIONS_KEPT + 3 }, (_, i) => markOpened("q", `s${i}`).then(() => keepSession("q", `s${i}`, state(i)))));
    const recent = ((await readCache<string[]>("recent")) ?? []).filter((k) => k.startsWith("sess:q:"));
    expect(recent).toHaveLength(SESSIONS_KEPT);
    expect(await cachedSession("q", "s0"), "the oldest went").toBeUndefined();
    expect(await cachedSession("q", `s${SESSIONS_KEPT + 2}`)).toEqual(state(SESSIONS_KEPT + 2));
  });
});
