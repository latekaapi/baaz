// The app's build hash (spec §4.2 Settings): SHA-256 over every file the
// app serves, path and bytes, sorted by path. The build records it
// (pwa/dist/build-hash.txt) and lists the files (/build.json); the phone
// hashes what it actually serves and shows the result, and tells each Mac
// in its hello. It is a version label, not tamper evidence: the code that
// works it out is the code being described, so an altered app can report
// any hash it likes.

export interface ServedFile {
  path: string;
  bytes: Uint8Array;
}

interface ManifestChunk {
  file: string;
  css?: string[];
  assets?: string[];
}

/** Every file the app serves, from Vite's manifest and the public folder. */
export function servedFiles(manifest: Record<string, ManifestChunk>, publicFiles: string[]): string[] {
  const files = new Set<string>(["/index.html"]);
  for (const chunk of Object.values(manifest)) {
    files.add(`/${chunk.file}`);
    for (const f of [...(chunk.css ?? []), ...(chunk.assets ?? [])]) files.add(`/${f}`);
  }
  for (const f of publicFiles) files.add(`/${f}`);
  return [...files].sort();
}

/** Hex SHA-256 over `path \0 length \0 bytes` for each file, sorted by path. */
export async function buildHash(files: ServedFile[]): Promise<string> {
  const enc = new TextEncoder();
  const parts: Uint8Array[] = [];
  for (const f of [...files].sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0))) {
    parts.push(enc.encode(`${f.path}\0${f.bytes.length}\0`), f.bytes);
  }
  const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    all.set(p, at);
    at += p.length;
  }
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", all));
  return [...digest].map((b) => b.toString(16).padStart(2, "0")).join("");
}

/** The first 16 hex digits, in groups of four. */
export function shortHash(hex: string): string {
  return (hex.slice(0, 16).match(/.{4}/g) ?? []).join(" ");
}

let mine: Promise<string | null> | null = null;

/** This app's build hash, worked out once per page. */
export function ownBuild(): Promise<string | null> {
  mine ??= servedHash();
  return mine;
}

/** The hash of what this page is served now (through the service worker's cache). */
export async function servedHash(): Promise<string | null> {
  try {
    const list = (await (await fetch("/build.json")).json()) as { files: string[] };
    const files: ServedFile[] = [];
    for (const path of list.files) {
      const res = await fetch(path);
      if (!res.ok) return null;
      files.push({ path, bytes: new Uint8Array(await res.arrayBuffer()) });
    }
    return await buildHash(files);
  } catch {
    return null;
  }
}
