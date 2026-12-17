// The phone's replay window agrees with the Mac's (replay.rs tests).
import { describe, expect, it } from "vitest";
import { MAX_EPOCHS, ReplayWindow } from "../src/proto/replay";

const NOW = 1_800_000_000_000;
const epoch = (ms: number, rand = 1) => ((BigInt(ms) << 16n) | BigInt(rand)).toString();

describe("replay window", () => {
  it("refuses a counter already seen in its epoch", () => {
    const w = new ReplayWindow();
    expect(w.accept(epoch(NOW), 1, NOW)).toBe(true);
    expect(w.accept(epoch(NOW), 1, NOW)).toBe(false);
    expect(w.accept(epoch(NOW), 2, NOW)).toBe(true);
  });

  it("refuses an epoch over 24 h away, and one older than every one remembered", () => {
    const w = new ReplayWindow();
    expect(w.accept(epoch(NOW - 25 * 3600_000), 1, NOW)).toBe(false);
    expect(w.accept(epoch(NOW - 1000), 1, NOW)).toBe(true);
    expect(w.accept(epoch(NOW - 2000), 1, NOW)).toBe(false);
  });

  it("keeps two live epochs, and at most 64", () => {
    const w = new ReplayWindow();
    for (let i = 0; i < MAX_EPOCHS + 5; i++) expect(w.accept(epoch(NOW + i), 1, NOW)).toBe(true);
    expect(w.state()).toHaveLength(MAX_EPOCHS);
    expect(w.accept(epoch(NOW + 1), 2, NOW), "evicted, so older than the oldest").toBe(false);
  });

  it("survives being stored and read back", () => {
    const w = new ReplayWindow();
    w.accept(epoch(NOW), 5, NOW);
    const again = new ReplayWindow(JSON.parse(JSON.stringify(w.state())));
    expect(again.accept(epoch(NOW), 5, NOW)).toBe(false);
    expect(again.accept(epoch(NOW), 6, NOW)).toBe(true);
  });
});
