// The owner's deploy steps: the deploy script refuses the placeholder host,
// and the keys script writes its secrets to a private file, printing none.
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

const node = (script: string, args: string[]) => spawnSync(process.execPath, [join("scripts", script), ...args], { encoding: "utf8" });
const scratch = () => mkdtempSync(join(tmpdir(), "baaz-deploy-test-"));

describe("deploy", () => {
  it("refuses_the_placeholder_host", () => {
    // A config whose route still holds the placeholder, whatever the real one says now.
    const toml = join(scratch(), "wrangler.toml");
    writeFileSync(toml, readFileSync("relay/wrangler.toml", "utf8").replace(/pattern = "[^"]*"/, 'pattern = "TODO-OWNER-HOST"'));
    const out = node("deploy.mjs", ["--check", "--config", toml]);
    expect(out.status).toBe(1);
    expect(out.stderr).toContain("TODO-OWNER-HOST");
  });

  it("goes_ahead_with_a_host", () => {
    const toml = join(scratch(), "wrangler.toml");
    writeFileSync(toml, readFileSync("relay/wrangler.toml", "utf8").replace("TODO-OWNER-HOST", "baaz.example.com"));
    const out = node("deploy.mjs", ["--check", "--config", toml]);
    expect(out.status).toBe(0);
    expect(out.stdout).toContain("ready to deploy");
  });

  it("serves_the_app_and_keeps_v1_for_the_relay", () => {
    const toml = readFileSync("relay/wrangler.toml", "utf8");
    expect(toml).toMatch(/\[assets\][^[]*directory = "\.\.\/pwa\/dist"/);
    expect(toml).toMatch(/run_worker_first = \["\/v1\/\*"\]/);
  });
});

describe("relay keys", () => {
  it("writes_private_secrets_and_prints_none", () => {
    const file = join(scratch(), "secrets.json");
    const out = node("relay-keys.mjs", ["mailto:owner@example.com", "--out", file]);
    expect(out.status).toBe(0);
    const secrets = JSON.parse(readFileSync(file, "utf8")) as Record<string, string>;
    expect(Object.keys(secrets).sort()).toEqual(["RELAY_ENROLL_SECRET", "VAPID_PRIVATE", "VAPID_PUBLIC", "VAPID_SUBJECT"]);
    expect(Buffer.from(secrets.VAPID_PUBLIC!, "base64url").length).toBe(65);
    expect(Buffer.from(secrets.RELAY_ENROLL_SECRET!, "base64url").length).toBe(32);
    expect(statSync(file).mode & 0o777).toBe(0o600);
    for (const key of ["VAPID_PRIVATE", "VAPID_PUBLIC", "RELAY_ENROLL_SECRET"]) expect(out.stdout + out.stderr).not.toContain(secrets[key]);
  });

  it("needs_a_contact_and_keeps_an_existing_file", () => {
    const file = join(scratch(), "secrets.json");
    expect(node("relay-keys.mjs", ["--out", file]).status).toBe(2);
    writeFileSync(file, "{}");
    expect(node("relay-keys.mjs", ["mailto:owner@example.com", "--out", file]).status).toBe(1);
    expect(readFileSync(file, "utf8")).toBe("{}");
  });
});

