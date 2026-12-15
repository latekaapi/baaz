import { readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import preact from "@preact/preset-vite";
import { defineConfig, type Plugin } from "vite";

const root = fileURLToPath(new URL(".", import.meta.url));

/**
 * Hands the service worker the list of built files to precache: every
 * emitted file plus the public ones, and a cache name that changes with it.
 */
function precache(): Plugin {
  return {
    name: "baaz-precache",
    apply: "build",
    generateBundle(_, bundle) {
      const built = Object.keys(bundle).filter((f) => f !== "sw.js" && !f.endsWith(".map") && !f.startsWith(".vite/"));
      const pub = readdirSync(`${root}public`);
      const files = ["/", ...built.filter((f) => f !== "index.html").map((f) => `/${f}`), ...pub.map((f) => `/${f}`)].sort();
      const version = built.filter((f) => f.startsWith("assets/")).sort().join(",");
      const sw = bundle["sw.js"];
      if (!sw || sw.type !== "chunk") throw new Error("no sw.js chunk");
      sw.code = sw.code.replace("__PRECACHE_FILES__", JSON.stringify(files).slice(1, -1)).replace("__PRECACHE_VERSION__", String(hash(version)));
    },
  };
}

function hash(text: string): number {
  let h = 2166136261;
  for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 16777619) >>> 0;
  return h;
}

export default defineConfig({
  root,
  plugins: [preact(), precache()],
  build: {
    outDir: "dist",
    emptyOutDir: true,
    manifest: true,
    target: "es2022",
    rollupOptions: {
      input: { index: `${root}index.html`, sw: `${root}src/sw.ts` },
      output: {
        entryFileNames: (chunk) => (chunk.name === "sw" ? "sw.js" : "assets/[name]-[hash].js"),
      },
    },
  },
  preview: { host: "127.0.0.1", port: 4173, strictPort: true },
  server: { host: "127.0.0.1", port: 5173, strictPort: true },
});
