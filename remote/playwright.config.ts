import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { defineConfig, devices } from "@playwright/test";

/** The local relay the phone and the sim Macs meet on (workerd, no account). */
export const RELAY_PORT = 8788;
// The relay's storage folder: the security tests read every byte the relay
// kept. Workers load this file again and must find the runner's folder.
process.env.BAAZ_RELAY_STATE ??= mkdtempSync(join(tmpdir(), "baaz-e2e-relay-"));
const relayState = process.env.BAAZ_RELAY_STATE;
/** How long /cmd waits for the Mac: a dropped frame shows as a 504 this soon. */
export const CMD_TIMEOUT_MS = 2000;

// The phone app in the installed Chrome (no browser download), as a Pixel 7.
export default defineConfig({
  testDir: "e2e",
  outputDir: "test-results",
  fullyParallel: false,
  workers: 1,
  reporter: [["list"]],
  globalSetup: "./e2e/support/setup.ts",
  use: {
    ...devices["Pixel 7"],
    channel: "chrome",
    headless: true,
    baseURL: "http://127.0.0.1:4173",
  },
  webServer: [
    {
      command: "npx vite preview --config pwa/vite.config.ts",
      url: "http://127.0.0.1:4173/",
      reuseExistingServer: false,
      timeout: 30_000,
    },
    {
      command: `node scripts/relay-dev-keys.mjs && npx wrangler dev --local --ip 127.0.0.1 --port ${RELAY_PORT} --config relay/wrangler.toml --persist-to ${relayState} --var RELAY_CMD_TIMEOUT_MS:${CMD_TIMEOUT_MS}`,
      url: `http://127.0.0.1:${RELAY_PORT}/v1/vapid`,
      env: { WRANGLER_SEND_METRICS: "false" },
      reuseExistingServer: false,
      timeout: 120_000,
    },
  ],
});
