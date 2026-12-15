import { defineConfig } from "vitest/config";

// One project per runtime: the protocol and PWA code under Node's WebCrypto.
export default defineConfig({
  test: {
    projects: [
      {
        test: { name: "protocol", environment: "node", include: ["protocol/test/**/*.test.ts"] },
      },
    ],
  },
});
