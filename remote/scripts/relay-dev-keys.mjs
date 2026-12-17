// Writes relay/.dev.vars (git-ignored) for `wrangler dev`: a fresh VAPID key
// pair and enrollment secret, for this machine only. Prints nothing secret.
import { writeFileSync, existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const target = fileURLToPath(new URL("../relay/.dev.vars", import.meta.url));
if (existsSync(target) && !process.argv.includes("--force")) {
  console.log("relay/.dev.vars exists (pass --force to replace it)");
  process.exit(0);
}
const pair = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]);
const jwk = await crypto.subtle.exportKey("jwk", pair.privateKey);
const pub = Buffer.from(await crypto.subtle.exportKey("raw", pair.publicKey)).toString("base64url");
const enroll = Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("base64url");
const lines = [
  `VAPID_PUBLIC=${pub}`,
  `VAPID_PRIVATE=${jwk.d}`,
  "VAPID_SUBJECT=mailto:dev@localhost.invalid",
  `RELAY_ENROLL_SECRET=${enroll}`,
];
writeFileSync(target, lines.join("\n") + "\n", { mode: 0o600 });
console.log("wrote relay/.dev.vars");
