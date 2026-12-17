// Builds the probe Baaz and the state seeder once, checks no agent CLI
// can be reached from the environment the suite gives Baaz, and hands the
// paths to the journeys through the environment.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { BARE_PATH } from "./baaz";

const remote = fileURLToPath(new URL("../..", import.meta.url));

function built(args: string[], name: string, kind: string): string {
  const out = execFileSync("cargo", ["build", "-q", ...args, "--message-format=json"], { cwd: `${remote}/..`, encoding: "utf8", maxBuffer: 256 * 1024 * 1024 });
  const bin = out
    .split("\n")
    .filter((l) => l.startsWith("{"))
    .map((l) => JSON.parse(l) as { reason?: string; target?: { name?: string; kind?: string[] }; executable?: string | null })
    .find((m) => m.reason === "compiler-artifact" && m.target?.name === name && m.target.kind?.includes(kind))?.executable;
  if (!bin) throw new Error(`cargo did not report ${name}`);
  return bin;
}

export default function setup(): void {
  // The probe build (the default features keep it): `--steps` drives it.
  process.env.BAAZ_MAC_BIN = built(["-p", "baaz", "--bin", "baaz"], "baaz", "bin");
  process.env.BAAZ_SEED_BIN = built(["-p", "baaz-core", "--example", "phone_seed"], "phone_seed", "example");
  // No real agent CLI on the PATH Baaz gets: only the stand-ins answer.
  for (const cli of ["codex", "claude", "muse", "agy", "gemini"]) {
    let found = "";
    try {
      found = execFileSync("/usr/bin/which", [cli], { env: { PATH: BARE_PATH }, encoding: "utf8" }).trim();
    } catch {
      found = "";
    }
    if (found) throw new Error(`no_real_cli: ${cli} resolves to ${found} on the suite's PATH`);
  }
  const vars = readFileSync(`${remote}/relay/.dev.vars`, "utf8");
  process.env.BAAZ_RELAY_ENROLL = /^RELAY_ENROLL_SECRET=(.*)$/m.exec(vars)?.[1] ?? "";
}
