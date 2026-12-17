import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import preact from "@preact/preset-vite";
import { defineConfig, type Plugin } from "vite";
import { buildHash, servedFiles } from "./src/buildhash";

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
      // The build record, the page itself and the worker are kept with the
      // shell: the app's build hash is worked out from what this worker
      // holds (the code the phone runs), never from the server's newer
      // files, and offline too.
      const record = ["/build.json", "/index.html", "/sw.js"];
      const files = [...new Set(["/", ...record, ...built.filter((f) => f !== "index.html").map((f) => `/${f}`), ...pub.map((f) => `/${f}`)])].sort();
      const version = built.filter((f) => f.startsWith("assets/")).sort().join(",");
      const sw = bundle["sw.js"];
      if (!sw || sw.type !== "chunk") throw new Error("no sw.js chunk");
      sw.code = sw.code.replace("__PRECACHE_FILES__", JSON.stringify(files).slice(1, -1)).replace("__PRECACHE_VERSION__", String(hash(version)));
    },
  };
}

/**
 * After the files are written: lists every served file in `/build.json`
 * and records their hash in `build-hash.txt` (what Settings should show).
 */
function buildRecord(): Plugin {
  return {
    name: "baaz-build-hash",
    apply: "build",
    async closeBundle() {
      const dist = `${root}dist/`;
      const manifest = JSON.parse(readFileSync(`${dist}.vite/manifest.json`, "utf8")) as Record<string, { file: string; css?: string[]; assets?: string[] }>;
      const files = servedFiles(manifest, readdirSync(`${root}public`));
      const hash = await buildHash(files.map((path) => ({ path, bytes: new Uint8Array(readFileSync(`${dist}${path.slice(1)}`)) })));
      writeFileSync(`${dist}build.json`, `${JSON.stringify({ files })}\n`);
      writeFileSync(`${dist}build-hash.txt`, `${hash}\n`);
      console.log(`build hash ${hash}`);
    },
  };
}

function hash(text: string): number {
  let h = 2166136261;
  for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 16777619) >>> 0;
  return h;
}

const pkg = JSON.parse(readFileSync(`${root}../package.json`, "utf8")) as { version: string };

export default defineConfig({
  root,
  define: { __BAAZ_VERSION__: JSON.stringify(pkg.version) },
  plugins: [preact(), precache(), buildRecord()],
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
