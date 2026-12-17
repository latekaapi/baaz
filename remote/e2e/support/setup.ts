// Builds the sim Mac once for the whole run and hands its path and the
// local relay's enrollment secret to the tests through the environment.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const remote = fileURLToPath(new URL("../..", import.meta.url));

export default function setup(): void {
  const out = execFileSync("cargo", ["build", "-q", "-p", "baaz-remote-sim", "--message-format=json"], {
    cwd: `${remote}/..`,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  const bin = out
    .split("\n")
    .filter((l) => l.startsWith("{"))
    .map((l) => JSON.parse(l) as { reason?: string; target?: { name?: string; kind?: string[] }; executable?: string | null })
    .find((m) => m.reason === "compiler-artifact" && m.target?.name === "baaz-remote-sim" && m.target.kind?.includes("bin"))?.executable;
  if (!bin) throw new Error("cargo did not report the baaz-remote-sim binary");
  process.env.BAAZ_SIM_BIN = bin;
  // The fixtures the sim serves by default, for tests that copy and change them.
  process.env.BAAZ_FIXTURES = `${remote}/../fixtures/claude-code`;
  const vars = readFileSync(`${remote}/relay/.dev.vars`, "utf8");
  process.env.BAAZ_RELAY_ENROLL = /^RELAY_ENROLL_SECRET=(.*)$/m.exec(vars)?.[1] ?? "";
}
