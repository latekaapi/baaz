// The relay's production secrets (spec §6.1, D1), for the owner to run:
//   npm run relay:keys -- mailto:<an address of your choosing>
// writes relay/.prod-secrets.json (git-ignored, readable by you only) with a
// fresh VAPID pair and enrollment secret, and prints the next steps. It
// prints nothing secret. `--out <file>` writes elsewhere; `--force` replaces.
import { existsSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const args = process.argv.slice(2);
const flag = (name) => args.includes(name);
const value = (name) => {
  const at = args.indexOf(name);
  return at >= 0 ? args[at + 1] : undefined;
};
const subject = args.find((a) => a.startsWith("mailto:") || a.startsWith("https://"));
if (!subject) {
  console.error("Give the contact push services may use: npm run relay:keys -- mailto:you@example.com");
  process.exit(2);
}
const target = value("--out") ?? fileURLToPath(new URL("../relay/.prod-secrets.json", import.meta.url));
if (existsSync(target) && !flag("--force")) {
  console.error(`${target} exists; pass --force to replace it (the Macs then need the new enrollment secret).`);
  process.exit(1);
}
const pair = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]);
const jwk = await crypto.subtle.exportKey("jwk", pair.privateKey);
const secrets = {
  VAPID_PUBLIC: Buffer.from(await crypto.subtle.exportKey("raw", pair.publicKey)).toString("base64url"),
  VAPID_PRIVATE: jwk.d,
  VAPID_SUBJECT: subject,
  RELAY_ENROLL_SECRET: Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("base64url"),
};
writeFileSync(target, JSON.stringify(secrets, null, 2) + "\n", { mode: 0o600 });
console.log(`Wrote ${target}. Next:
  1. npx wrangler secret bulk ${target} --config relay/wrangler.toml
  2. Keep RELAY_ENROLL_SECRET from that file for each Mac (Settings › Devices › Relay).
  3. Delete the file.`);
