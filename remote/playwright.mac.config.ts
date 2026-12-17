// The phone against the real Baaz (`npm run e2e:mac`): the same local relay
// and phone app as the sim suite, with Baaz's probe build in place of the
// sim, on scratch state, with stand-ins for every agent CLI. It opens a
// Baaz window, so it runs only when the screen is free.
import { defineConfig } from "@playwright/test";
import base from "./playwright.config";

export default defineConfig({
  ...base,
  testDir: "e2e-mac",
  outputDir: "test-results-mac",
  globalSetup: "./e2e-mac/support/setup.ts",
  timeout: 240_000,
  use: { ...base.use, actionTimeout: 30_000, navigationTimeout: 30_000 },
  expect: { timeout: 30_000 },
});
