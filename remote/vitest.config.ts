import { cloudflareTest } from "@cloudflare/vitest-pool-workers";
import { defineConfig } from "vitest/config";

// One project per runtime: the protocol and PWA code under Node's WebCrypto,
// the relay inside workerd (the runtime it is deployed to).
export default defineConfig({
  test: {
    projects: [
      {
        test: { name: "protocol", environment: "node", include: ["protocol/test/**/*.test.ts"] },
      },
      {
        plugins: [
          cloudflareTest({
            wrangler: { configPath: "./relay/wrangler.toml" },
            miniflare: { bindings: { RELAY_ENROLL_SECRET: "test-enroll-secret" } },
          }),
        ],
        test: { name: "relay", include: ["relay/test/**/*.test.ts"] },
      },
    ],
  },
});
