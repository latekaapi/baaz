// Push in the service worker (spec §4.3): a decrypted push becomes a
// notification; its Approve / Deny action seals one decide command and
// posts it to the relay's /cmd, then the notification says what happened.
// Installed on whatever `self` it is given, so tests can hand it a fake.
import { senderEpoch } from "./proto/replay";
import { frameKeysFromBase, open, seal } from "./proto/seal";
import type { Pairing } from "./store";

export interface PushAsk {
  id: string;
  kind: string;
  /** The Once answer's choice: the only approval a notification can give. */
  approve_choice: string;
  deny_choice: string;
  /** The whole command or detail being approved. */
  detail?: string;
}

export interface PushPayload {
  mac_id: string;
  pair_id: string;
  sid: string;
  title: string;
  body: string;
  ask?: PushAsk;
  tag: string;
}

/** The most of a detail a notification body shows on one line. */
export const BODY_MAX = 120;

export function parsePayload(text: string): PushPayload | null {
  try {
    const v = JSON.parse(text) as Record<string, unknown>;
    for (const k of ["mac_id", "pair_id", "sid", "title", "body", "tag"]) if (typeof v[k] !== "string") return null;
    const ask = v.ask as Record<string, unknown> | undefined;
    const okAsk = ask && typeof ask.id === "string" && typeof ask.kind === "string" && typeof ask.approve_choice === "string" && typeof ask.deny_choice === "string";
    return { ...(v as unknown as PushPayload), ask: okAsk ? (ask as unknown as PushAsk) : undefined };
  } catch {
    return null;
  }
}

/** Approve is offered only when the whole detail shows: one line, ≤ 120 characters. Never on a clipped command. */
export function fits(ask: PushAsk | undefined): ask is PushAsk {
  return !!ask && ask.kind === "approval" && typeof ask.detail === "string" && ask.detail.length > 0 && ask.detail.length <= BODY_MAX && !/[\r\n]/.test(ask.detail);
}

export interface Shown {
  title: string;
  options: NotificationOptions & { actions?: { action: string; title: string }[]; renotify?: boolean };
}

/**
 * Approve and Deny are offered only when `allowed`: the person turned on
 * "Approve from notifications" and "Require unlock to approve" is off. On
 * Android a notification's buttons work from the lock screen, so by default
 * a notification offers Open only.
 */
export function notificationFor(p: PushPayload, allowed = false): Shown {
  const approvable = allowed && fits(p.ask);
  return {
    title: p.title,
    options: {
      body: approvable ? p.ask!.detail : p.body,
      tag: p.tag,
      renotify: true,
      data: p,
      actions: approvable
        ? [
            { action: "approve", title: "Approve" },
            { action: "deny", title: "Deny" },
          ]
        : [{ action: "open", title: "Open" }],
    },
  };
}

export const RESULT = {
  approved: "Approved",
  denied: "Denied",
  settled: "Answered on the Mac",
  unreachable: "Mac unreachable — tap to open",
} as const;

export interface PushDeps {
  pairing(pairId: string): Promise<Pairing | undefined>;
  /** The Mac's clock minus the phone's (ms), as the page last measured it. */
  skew(pairId: string): Promise<number>;
  /** Whether approvals need the screen lock: then no action answers from a notification. */
  unlockRequired(): Promise<boolean>;
  /** Whether the person turned on "Approve from notifications" (off by default). */
  approveFromNotification(): Promise<boolean>;
  fetch: typeof fetch;
  now(): number;
}

/** The relay's HTTP origin for a ws:// or wss:// relay. */
const httpOf = (relay: string) => relay.replace(/^ws(s?):\/\//, "http$1://");

/** Sends the action's decide command; what the notification should say after. */
export async function act(p: PushPayload, action: "approve" | "deny", deps: PushDeps): Promise<string> {
  const ask = p.ask;
  const pairing = await deps.pairing(p.pair_id);
  if (!ask || !pairing) return RESULT.unreachable;
  const keys = await frameKeysFromBase(pairing.base, pairing.pair_id);
  const now = deps.now() + (await deps.skew(p.pair_id).catch(() => 0));
  // The worker is its own sender: a fresh epoch for each wake.
  const epoch = senderEpoch(now);
  const cmd = {
    t: "cmd",
    cmd_id: crypto.randomUUID(),
    issued_at: now,
    op: "decide",
    sid: p.sid,
    ask_id: ask.id,
    choice: action === "approve" ? ask.approve_choice : ask.deny_choice,
  };
  const frame = await seal(keys, "p2m", epoch, 1, new TextEncoder().encode(JSON.stringify(cmd)));
  let reply: Response;
  try {
    reply = await deps.fetch(`${httpOf(pairing.relay)}/v1/m/${pairing.mac_id}/phone/${pairing.pair_id}/cmd`, {
      method: "POST",
      headers: { Authorization: `Bearer ${pairing.token}`, "Content-Type": "application/json" },
      body: frame,
    });
  } catch {
    return RESULT.unreachable;
  }
  if (!reply.ok) return RESULT.unreachable;
  const opened = await open(keys, "m2p", await reply.text());
  if (!opened.ok) return RESULT.unreachable;
  const msg = JSON.parse(new TextDecoder().decode(opened.plain)) as { t?: string; cmd_id?: string; ok?: boolean; code?: string };
  // Only the answer to this command counts: a relay could hand back an older one.
  if (msg.cmd_id !== cmd.cmd_id) return RESULT.unreachable;
  if (msg.t === "ack" && msg.ok === true) return action === "approve" ? RESULT.approved : RESULT.denied;
  if (msg.t === "error" && msg.code === "ask_settled") return RESULT.settled;
  return RESULT.unreachable;
}

/** The parts of a service worker scope push needs. */
export interface PushScope {
  addEventListener(type: "push", fn: (e: { data: { text(): string } | null; waitUntil(p: Promise<unknown>): void }) => void): void;
  addEventListener(
    type: "notificationclick",
    fn: (e: { action: string; notification: { data: unknown; tag: string; close(): void }; waitUntil(p: Promise<unknown>): void }) => void,
  ): void;
  registration: { showNotification(title: string, options?: NotificationOptions): Promise<void> };
  clients: {
    matchAll(o: { type: "window"; includeUncontrolled: boolean }): Promise<readonly { url: string; focus?(): Promise<unknown>; navigate?(url: string): Promise<unknown> }[]>;
    openWindow(url: string): Promise<unknown>;
  };
}

/** Keeps the worker alive for `work`; a test's (untrusted) event may refuse. */
function keep(e: { waitUntil(p: Promise<unknown>): void }, work: Promise<unknown>): void {
  try {
    e.waitUntil(work);
  } catch {
    // Not a browser-dispatched event: the work still runs.
  }
}

/** Whether a notification may answer: opted in, and no screen lock asked for. */
const actionsAllowed = async (deps: PushDeps) => (await deps.approveFromNotification()) && !(await deps.unlockRequired());

export function installPush(scope: PushScope, deps: PushDeps): void {
  scope.addEventListener("push", (e) => {
    const p = e.data ? parsePayload(e.data.text()) : null;
    if (!p) return;
    keep(
      e,
      actionsAllowed(deps).then((allowed) => {
        const shown = notificationFor(p, allowed);
        return scope.registration.showNotification(shown.title, shown.options);
      }),
    );
  });

  scope.addEventListener("notificationclick", (e) => {
    const p = e.notification.data as (PushPayload & { done?: boolean }) | null;
    e.notification.close();
    if (!p) return;
    const action = e.action;
    if ((action === "approve" || action === "deny") && !p.done) {
      keep(
        e,
        (async () => {
          // One shown before the setting changed opens the session instead.
          if (!(await actionsAllowed(deps))) return openSession(scope, p);
          const said = await act(p, action, deps);
          await scope.registration.showNotification(p.title, { body: said, tag: p.tag, data: { ...p, done: said !== RESULT.unreachable } });
        })(),
      );
      return;
    }
    keep(e, openSession(scope, p));
  });
}

/** Opens the session the notification is about, in a window of the app. */
async function openSession(scope: PushScope, p: PushPayload): Promise<void> {
  const path = `/s/${p.pair_id}/${encodeURIComponent(p.sid)}`;
  const open = await scope.clients.matchAll({ type: "window", includeUncontrolled: true });
  const win = open.find((c) => c.focus);
  if (win?.navigate && win.focus) {
    await win.navigate(path);
    await win.focus();
  } else await scope.clients.openWindow(path);
}
