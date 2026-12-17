// The service worker's push handlers on a fake `self`: what a push shows,
// and what each notification action sends to the relay.
import { describe, expect, it } from "vitest";
import { hkdfBase } from "../src/proto/crypto";
import { frameKeys, open, seal } from "../src/proto/seal";
import type { Pairing } from "../src/store";
import { installPush, RESULT, type PushDeps, type PushPayload, type PushScope } from "../src/sw-push";

const K_PAIR = new Uint8Array(32).fill(7);
const pairing = async (): Promise<Pairing> => ({
  pair_id: "pair-1", mac_id: "a".repeat(26), mac_name: "Studio Mac", relay: "ws://127.0.0.1:8788",
  token: "bearer-token", base: await hkdfBase(K_PAIR), paired_at: 1,
});

const payload = (detail: string | undefined, kind = "approval"): PushPayload => ({
  mac_id: "a".repeat(26), pair_id: "pair-1", sid: "s-1", title: "Studio Mac · Fix the build", body: "Run a command", tag: "s-1",
  ask: { id: "ask-1", kind, approve_choice: "allow_once", deny_choice: "deny", ...(detail === undefined ? {} : { detail }) },
});

type Shown = { title: string; options?: NotificationOptions & { actions?: { action: string }[] } };

function fakeSelf(deps: Partial<PushDeps> = {}) {
  const listeners = new Map<string, (e: never) => void>();
  const shown: Shown[] = [];
  const opened: string[] = [];
  const waits: Promise<unknown>[] = [];
  const scope: PushScope = {
    addEventListener: (type: string, fn: (e: never) => void) => listeners.set(type, fn),
    registration: { showNotification: async (title, options) => void shown.push({ title, options }) },
    clients: { matchAll: async () => [], openWindow: async (url) => void opened.push(url) },
  } as PushScope;
  const sent: { url: string; init: RequestInit }[] = [];
  installPush(scope, {
    pairing: async () => pairing(),
    skew: async () => 0,
    unlockRequired: async () => false,
    approveFromNotification: async () => true,
    fetch: (async () => new Response(null, { status: 409 })) as typeof fetch,
    now: () => Date.now(),
    ...deps,
  });
  const fire = async (type: string, e: Record<string, unknown>) => {
    listeners.get(type)!({ ...e, waitUntil: (p: Promise<unknown>) => waits.push(p) } as never);
    await Promise.all(waits);
  };
  return {
    shown, opened, sent,
    push: (p: unknown) => fire("push", { data: { text: () => JSON.stringify(p) } }),
    click: (data: unknown, action = "") => fire("notificationclick", { action, notification: { data, tag: "s-1", close() {} } }),
  };
}

/** A relay that opens the sealed command and answers as the Mac would. */
function relayAnswering(answer: (cmd: Record<string, unknown>) => Record<string, unknown>, sent: { url: string; init: RequestInit }[]) {
  return (async (url: string, init: RequestInit) => {
    sent.push({ url, init });
    const keys = await frameKeys(K_PAIR, "pair-1");
    const opened = await open(keys, "p2m", String(init.body));
    if (!opened.ok) return new Response("bad frame", { status: 400 });
    const cmd = JSON.parse(new TextDecoder().decode(opened.plain)) as Record<string, unknown>;
    const reply = await seal(keys, "m2p", "1", 1, new TextEncoder().encode(JSON.stringify(answer(cmd))));
    return new Response(reply, { status: 200 });
  }) as unknown as typeof fetch;
}

describe("sw_handlers", () => {
  it("by default a notification offers Open only, and Approve from it sends nothing", async () => {
    const sent: { url: string; init: RequestInit }[] = [];
    const sw = fakeSelf({ approveFromNotification: async () => false, fetch: relayAnswering((cmd) => ({ t: "ack", cmd_id: cmd.cmd_id, ok: true, result: null }), sent) });
    await sw.push(payload("cargo test"));
    expect(sw.shown[0]!.options!.actions!.map((a) => a.action)).toEqual(["open"]);
    await sw.click(payload("cargo test"), "approve");
    expect(sent).toEqual([]);
    expect(sw.opened).toEqual(["/s/pair-1/s-1"]);
  });

  it("with unlock required, a notification offers Open only and Approve sends nothing", async () => {
    const sent: { url: string; init: RequestInit }[] = [];
    const sw = fakeSelf({ unlockRequired: async () => true, fetch: relayAnswering((cmd) => ({ t: "ack", cmd_id: cmd.cmd_id, ok: true, result: null }), sent) });
    await sw.push(payload("cargo test"));
    expect(sw.shown[0]!.options!.actions!.map((a) => a.action)).toEqual(["open"]);
    expect(sw.shown[0]!.options!.body, "the command is not shown as approvable").toBe("Run a command");
    // One shown before the setting was turned on.
    await sw.click(payload("cargo test"), "approve");
    expect(sent).toEqual([]);
    expect(sw.opened).toEqual(["/s/pair-1/s-1"]);
  });

  it("a short approval shows its whole command with Approve and Deny", async () => {
    const sw = fakeSelf();
    await sw.push(payload("cargo test -p upload"));
    expect(sw.shown).toHaveLength(1);
    expect(sw.shown[0]!.options).toMatchObject({ body: "cargo test -p upload", tag: "s-1" });
    expect(sw.shown[0]!.options!.actions!.map((a) => a.action)).toEqual(["approve", "deny"]);
  });

  it("long_command_has_no_approve_action", async () => {
    const sw = fakeSelf();
    await sw.push(payload("x".repeat(121)));
    await sw.push(payload("cargo test\nrm -rf target"));
    await sw.push(payload(undefined));
    await sw.push(payload("Pick one", "question"));
    for (const n of sw.shown) expect(n.options!.actions!.map((a) => a.action)).toEqual(["open"]);
    // The longest that still fits.
    await sw.push(payload("y".repeat(120)));
    expect(sw.shown.at(-1)!.options!.actions!.map((a) => a.action)).toEqual(["approve", "deny"]);
  });

  it("Approve sends the Once choice to /cmd and says Approved", async () => {
    const sent: { url: string; init: RequestInit }[] = [];
    let got: Record<string, unknown> = {};
    const sw = fakeSelf({ fetch: relayAnswering((cmd) => ((got = cmd), { t: "ack", cmd_id: cmd.cmd_id, ok: true, result: null }), sent) });
    await sw.click(payload("cargo test"), "approve");
    expect(sent[0]!.url).toBe(`http://127.0.0.1:8788/v1/m/${"a".repeat(26)}/phone/pair-1/cmd`);
    expect((sent[0]!.init.headers as Record<string, string>).Authorization).toBe("Bearer bearer-token");
    expect(got).toMatchObject({ t: "cmd", op: "decide", sid: "s-1", ask_id: "ask-1", choice: "allow_once" });
    expect(sw.shown.at(-1)!.options).toMatchObject({ body: RESULT.approved, tag: "s-1" });
  });

  it("Deny sends the deny choice; an ask settled on the Mac says so", async () => {
    let got: Record<string, unknown> = {};
    const sw = fakeSelf({ fetch: relayAnswering((cmd) => ((got = cmd), { t: "error", cmd_id: cmd.cmd_id, code: "ask_settled", message: "" }), []) });
    await sw.click(payload("cargo test"), "deny");
    expect(got.choice).toBe("deny");
    expect(sw.shown.at(-1)!.options!.body).toBe(RESULT.settled);
  });

  it("an unreachable Mac says so, and the next tap opens the session", async () => {
    const sw = fakeSelf();
    await sw.click(payload("cargo test"), "approve");
    const after = sw.shown.at(-1)!;
    expect(after.options!.body).toBe(RESULT.unreachable);
    await sw.click(after.options!.data);
    expect(sw.opened).toEqual(["/s/pair-1/s-1"]);
  });

  it("notification_approve_is_once", async () => {
    const sent: Record<string, unknown>[] = [];
    const sw = fakeSelf({ fetch: relayAnswering((cmd) => (sent.push(cmd), { t: "ack", cmd_id: cmd.cmd_id, ok: true, result: null }), []) });
    // A notification offers Approve, Deny or Open, never a wider answer.
    await sw.push(payload("cargo test"));
    for (const n of sw.shown) for (const a of n.options!.actions!) expect(["approve", "deny", "open"]).toContain(a.action);
    // Approve sends exactly the Once choice; Deny the deny choice.
    await sw.click(payload("cargo test"), "approve");
    await sw.click(payload("cargo test"), "deny");
    expect(sent.map((c) => c.choice)).toEqual(["allow_once", "deny"]);
    // Any other action, however named, sends nothing and opens the session.
    for (const action of ["always", "session", "allow_always", "allow_session", "approve_always", ""]) await sw.click(payload("cargo test"), action);
    expect(sent).toHaveLength(2);
    expect(sw.opened).toHaveLength(6);
  });

  it("only the answer to this command counts", async () => {
    // A relay hands back an older sealed ack (another cmd_id), or the Mac says ok: false.
    const old = fakeSelf({ fetch: relayAnswering(() => ({ t: "ack", cmd_id: "an-earlier-command", ok: true, result: null }), []) });
    await old.click(payload("cargo test"), "approve");
    expect(old.shown.at(-1)!.options!.body).toBe(RESULT.unreachable);
    const failed = fakeSelf({ fetch: relayAnswering((cmd) => ({ t: "ack", cmd_id: cmd.cmd_id, ok: false, result: null }), []) });
    await failed.click(payload("cargo test"), "approve");
    expect(failed.shown.at(-1)!.options!.body).toBe(RESULT.unreachable);
  });

  it("commands carry the Mac's clock", async () => {
    let got: Record<string, unknown> = {};
    const sw = fakeSelf({ skew: async () => 11 * 60_000, now: () => 1_800_000_000_000, fetch: relayAnswering((cmd) => ((got = cmd), { t: "ack", cmd_id: cmd.cmd_id, ok: true, result: null }), []) });
    await sw.click(payload("cargo test"), "approve");
    expect(got.issued_at).toBe(1_800_000_000_000 + 11 * 60_000);
  });

  it("a settled notification does not send again", async () => {
    const sent: { url: string; init: RequestInit }[] = [];
    const sw = fakeSelf({ fetch: relayAnswering((cmd) => ({ t: "ack", cmd_id: cmd.cmd_id, ok: true, result: null }), sent) });
    await sw.click(payload("cargo test"), "approve");
    await sw.click(sw.shown.at(-1)!.options!.data, "approve");
    expect(sent).toHaveLength(1);
    expect(sw.opened).toEqual(["/s/pair-1/s-1"]);
  });
});
