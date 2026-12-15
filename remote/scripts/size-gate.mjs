// The initial-JS budget (spec §4.1): the gzip size of the JavaScript the
// app's page loads before it can draw (its entry and that entry's static
// imports, from Vite's build manifest) must stay within 60 KB.
// usage: node scripts/size-gate.mjs [dist dir]   (default pwa/dist)

export const BUDGET = 60 * 1024;

/** The files the entry pulls in before first paint, from a Vite manifest. */
export function initialFiles(manifest, entry = "index.html") {
  const seen = new Set();
  const files = [];
  const visit = (key) => {
    if (seen.has(key)) return;
    seen.add(key);
    const chunk = manifest[key];
    if (!chunk) throw new Error(`manifest has no ${key}`);
    if (chunk.file.endsWith(".js")) files.push(chunk.file);
    for (const dep of chunk.imports ?? []) visit(dep);
  };
  visit(entry);
  return files;
}

export async function gzipSize(bytes) {
  const stream = new Blob([bytes]).stream().pipeThrough(new CompressionStream("gzip"));
  return (await new Response(stream).arrayBuffer()).byteLength;
}

/** { files: [{file, gzip}], total, over } for a manifest and a file reader. */
export async function measure(manifest, read, budget = BUDGET) {
  const files = [];
  for (const file of initialFiles(manifest)) files.push({ file, gzip: await gzipSize(await read(file)) });
  const total = files.reduce((n, f) => n + f.gzip, 0);
  return { files, total, over: total > budget };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const { readFile } = await import("node:fs/promises");
  const dist = process.argv[2] ?? new URL("../pwa/dist/", import.meta.url).pathname;
  const manifest = JSON.parse(await readFile(`${dist}/.vite/manifest.json`, "utf8"));
  const result = await measure(manifest, (f) => readFile(`${dist}/${f}`));
  for (const f of result.files) console.log(`${(f.gzip / 1024).toFixed(1).padStart(6)} KB  ${f.file}`);
  console.log(`initial JS ${(result.total / 1024).toFixed(1)} KB gzip of ${BUDGET / 1024} KB: ${result.over ? "OVER BUDGET" : "ok"}`);
  process.exit(result.over ? 1 : 0);
}
