import { cloudflareTest } from "@cloudflare/vitest-pool-workers";
import { defineConfig } from "vitest/config";

// A VAPID key pair made fresh for each run: no key is committed.
const vapid = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]);
const jwk = await crypto.subtle.exportKey("jwk", vapid.privateKey);
const raw = new Uint8Array(await crypto.subtle.exportKey("raw", vapid.publicKey));
const b64url = (b: Uint8Array) => Buffer.from(b).toString("base64url");

// One project per runtime: the protocol and PWA code under Node's WebCrypto,
// the relay inside workerd (the runtime it is deployed to).
export default defineConfig({
  test: {
    projects: [
      {
        test: { name: "protocol", environment: "node", include: ["protocol/test/**/*.test.ts", "pwa/test/**/*.test.ts", "scripts/test/**/*.test.ts"] },
      },
      {
        plugins: [
          cloudflareTest({
            wrangler: { configPath: "./relay/wrangler.toml" },
            miniflare: {
              bindings: {
                RELAY_ENROLL_SECRET: "test-enroll-secret",
                RELAY_CMD_TIMEOUT_MS: "500",
                VAPID_PUBLIC: b64url(raw),
                VAPID_PRIVATE: jwk.d!,
                VAPID_SUBJECT: "mailto:relay-test@example.invalid",
              },
            },
          }),
        ],
        test: { name: "relay", include: ["relay/test/**/*.test.ts"] },
      },
    ],
  },
});
