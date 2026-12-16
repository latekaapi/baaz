// Deploys the relay with the PWA as its static assets (spec §6.1, D2), for
// the owner to run: npm run deploy. It refuses while relay/wrangler.toml
// still names the placeholder host. `--check` only checks; `--config <file>`
// checks another file.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const args = process.argv.slice(2);
const at = args.indexOf("--config");
const config = at >= 0 ? args[at + 1] : fileURLToPath(new URL("../relay/wrangler.toml", import.meta.url));
if (readFileSync(config, "utf8").includes("TODO-OWNER-HOST")) {
  console.error("Put your hostname in relay/wrangler.toml `routes` first (it still says TODO-OWNER-HOST).");
  process.exit(1);
}
if (args.includes("--check")) {
  console.log("ready to deploy");
  process.exit(0);
}
const run = (cmd, cmdArgs) => execFileSync(cmd, cmdArgs, { stdio: "inherit", cwd: fileURLToPath(new URL("..", import.meta.url)) });
run("npm", ["run", "build"]);
run("npx", ["wrangler", "deploy", "--config", config]);
