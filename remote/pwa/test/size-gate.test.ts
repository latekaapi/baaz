// The size gate counts the entry and its static imports, not lazy chunks,
// and fails a build whose initial JS is over 60 KB gzip.
import { describe, expect, it } from "vitest";
import { BUDGET, initialFiles, measure } from "../../scripts/size-gate.mjs";

/** Incompressible bytes: gzip cannot shrink them. */
function noise(n: number): Uint8Array {
  const out = new Uint8Array(n);
  for (let i = 0; i < n; i += 65536) crypto.getRandomValues(out.subarray(i, Math.min(n, i + 65536)));
  return out;
}

const manifest = {
  "index.html": { file: "assets/index.js", imports: ["_vendor.js"] },
  "_vendor.js": { file: "assets/vendor.js" },
  "src/lazy.tsx": { file: "assets/lazy.js" },
  "src/sw.ts": { file: "sw.js" },
};

describe("size gate", () => {
  it("counts the entry and its static imports only", () => {
    expect(initialFiles(manifest)).toEqual(["assets/index.js", "assets/vendor.js"]);
  });

  it("passes a small build", async () => {
    const files: Record<string, Uint8Array> = { "assets/index.js": noise(10_000), "assets/vendor.js": noise(20_000) };
    const result = await measure(manifest, (f) => files[f]!);
    expect(result.over).toBe(false);
  });

  it("fails on an over-budget planted import", async () => {
    const files: Record<string, Uint8Array> = { "assets/index.js": noise(10_000), "assets/vendor.js": noise(BUDGET) };
    const result = await measure(manifest, (f) => files[f]!);
    expect(result.total).toBeGreaterThan(BUDGET);
    expect(result.over).toBe(true);
  });
});
