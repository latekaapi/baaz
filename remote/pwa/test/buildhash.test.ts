// The phone's build hash: SHA-256 over every file the app serves, as the
// build lists them from Vite's manifest; any change to any file shows.
import { describe, expect, it } from "vitest";
import { buildHash, servedFiles, shortHash } from "../src/buildhash";

const manifest = {
  "index.html": { file: "assets/index-abc.js", src: "index.html", isEntry: true, imports: ["_vendor.js"], css: ["assets/index-abc.css"] },
  "_vendor.js": { file: "assets/vendor-def.js" },
  "src/sw.ts": { file: "sw.js", isEntry: true },
};
const enc = (s: string) => new TextEncoder().encode(s);

describe("build hash", () => {
  it("hash_matches_build_manifest", async () => {
    const files = servedFiles(manifest, ["manifest.webmanifest", "icon-192.png"]);
    expect(files).toEqual([
      "/assets/index-abc.css",
      "/assets/index-abc.js",
      "/assets/vendor-def.js",
      "/icon-192.png",
      "/index.html",
      "/manifest.webmanifest",
      "/sw.js",
    ]);
    const bytes = new Map(files.map((f) => [f, enc(`contents of ${f}`)]));
    const whole = await buildHash(files.map((path) => ({ path, bytes: bytes.get(path)! })));
    expect(whole).toMatch(/^[0-9a-f]{64}$/);
    // Order does not matter; every file and every byte does.
    expect(await buildHash([...files].reverse().map((path) => ({ path, bytes: bytes.get(path)! })))).toBe(whole);
    for (const changed of files) {
      const altered = files.map((path) => ({ path, bytes: path === changed ? enc(`contents of ${path}!`) : bytes.get(path)! }));
      expect(await buildHash(altered), changed).not.toBe(whole);
    }
    expect(await buildHash(files.slice(1).map((path) => ({ path, bytes: bytes.get(path)! }))), "a file left out").not.toBe(whole);
  });

  it("shows in four groups of four", () => {
    expect(shortHash("0123456789abcdef".repeat(4))).toBe("0123 4567 89ab cdef");
  });
});
