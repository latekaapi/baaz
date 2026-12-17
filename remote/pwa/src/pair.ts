// The phone's half of pairing (spec §2.3) over the relay's slot socket:
// p1 commit → p2 (verify the Mac's signature) → p3 reveal → four emoji the
// person compares → p4 confirm → p5 (sealed: pair id, relay token, name).
// Nothing is kept unless every step holds.
import { decode, encode } from "./proto/b64";
import { ed25519Verify, hkdfBase, randomBytes, x25519, x25519Agree } from "./proto/crypto";
import { macIdOf } from "./proto/ids";
import type { PairLink } from "./proto/link";
import { commitOf, confirmHolds, confirmTag, derive, signedByMac, transcript } from "./proto/pairing";
import { sasEmoji, type SasEmoji } from "./proto/sas";
import { frameKeys, open, peekPair } from "./proto/seal";
import type { Pairing } from "./store";

export type PairFailure = "expired" | "unreachable" | "bad_signature" | "mismatch" | "declined" | "bad_confirm" | "closed";

export class PairError extends Error {
  constructor(readonly why: PairFailure) {
    super(why);
  }
}

export interface PairHooks {
  /** Show the four emoji; resolve true when the person says they match. */
  compare(emoji: SasEmoji[]): Promise<boolean>;
  /** Waiting for the Mac after the person said they match. */
  waiting?(): void;
}

/** A socket whose messages are read in order, one at a time. */
interface SlotSocket {
  next(): Promise<Record<string, unknown>>;
  send(v: unknown): void;
  close(): void;
  /** Settles when the relay or the Mac ends the slot. */
  closed: Promise<void>;
}

function slotSocket(url: string, token: string): Promise<SlotSocket> {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url, ["baaz-relay.1", `bearer.${token}`]);
    const queue: Record<string, unknown>[] = [];
    const waiters: ((v: Record<string, unknown> | null) => void)[] = [];
    let closed = false;
    let ended!: () => void;
    const ends = new Promise<void>((res) => (ended = res));
    const deliver = (v: Record<string, unknown> | null) => {
      const w = waiters.shift();
      if (w) w(v);
      else if (v) queue.push(v);
    };
    ws.onmessage = (e) => {
      try {
        const v: unknown = JSON.parse(String(e.data));
        if (typeof v === "object" && v !== null) deliver(v as Record<string, unknown>);
      } catch {
        // Not a pairing message.
      }
    };
    ws.onclose = () => {
      closed = true;
      ended();
      while (waiters.length) deliver(null);
    };
    ws.onerror = () => reject(new PairError("unreachable"));
    ws.onopen = () =>
      resolve({
        next: () =>
          queue.length
            ? Promise.resolve(queue.shift()!)
            : closed
              ? Promise.reject(new PairError("closed"))
              : new Promise((res, rej) => waiters.push((v) => (v ? res(v) : rej(new PairError("closed"))))),
        send: (v) => ws.send(JSON.stringify(v)),
        close: () => ws.close(1000),
        closed: ends,
      });
  });
}

const bytes = (v: unknown): Uint8Array => {
  if (typeof v !== "string") throw new PairError("closed");
  return decode(v);
};

export async function pair(link: PairLink, deviceName: string, hooks: PairHooks): Promise<Pairing> {
  if (Date.now() > link.e) throw new PairError("expired");
  const macPub = decode(link.k);
  if ((await macIdOf(macPub)) !== link.m) throw new PairError("bad_signature");
  const slot = decode(link.s);
  const socket = await slotSocket(`${link.r}/v1/m/${link.m}/pair/${link.s}`, link.t);
  try {
    const mine = await x25519();
    const np = randomBytes(32);
    const commit = await commitOf(mine.publicKey, np);
    socket.send({ t: "p1", commit: encode(commit), device_name: deviceName });

    const p2 = await socket.next();
    if (p2.t !== "p2") throw new PairError("closed");
    const emPub = bytes(p2.e_pub);
    const nm = bytes(p2.n);
    if (!(await ed25519Verify(macPub, signedByMac({ slot, commit, emPub, nm }), bytes(p2.sig)))) {
      throw new PairError("bad_signature");
    }
    const ss = await x25519Agree(mine.privateKey, emPub);
    const th = await transcript({ macId: link.m, slot, commit, emPub, nm, epPub: mine.publicKey, np });
    const keys = await derive(ss, th);
    ss.fill(0);
    socket.send({ t: "p3", e_pub: encode(mine.publicKey), n: encode(np) });

    const declined = socket.closed.then(() => {
      throw new PairError("declined");
    });
    if (!(await Promise.race([hooks.compare(sasEmoji(keys.sas)), declined]))) throw new PairError("mismatch");
    socket.send({ t: "p4", mac: encode(await confirmTag(keys.kConf, "phone", th)) });
    hooks.waiting?.();

    let p5: Record<string, unknown>;
    try {
      p5 = await socket.next();
    } catch {
      throw new PairError("declined");
    }
    const frame = typeof p5.frame === "string" ? p5.frame : "";
    const pairId = peekPair(frame);
    if (p5.t !== "p5" || !pairId) throw new PairError("bad_confirm");
    const opened = await open(await frameKeys(keys.kPair, pairId), "m2p", frame);
    if (!opened.ok) throw new PairError("bad_confirm");
    const body = JSON.parse(new TextDecoder().decode(opened.plain)) as Record<string, unknown>;
    if (body.pair_id !== pairId || !(await confirmHolds(keys.kConf, "mac", th, bytes(body.confirm)))) {
      throw new PairError("bad_confirm");
    }
    const pairing: Pairing = {
      pair_id: pairId,
      mac_id: link.m,
      mac_name: typeof body.mac_name === "string" && body.mac_name ? body.mac_name : "Mac",
      relay: link.r,
      token: encode(bytes(body.relay_token)),
      base: await hkdfBase(keys.kPair),
      paired_at: Date.now(),
    };
    keys.kPair.fill(0);
    keys.kConf.fill(0);
    return pairing;
  } finally {
    socket.close();
  }
}

/** A name for this phone the Mac shows in its Devices list. */
export function deviceName(): string {
  const ua = navigator.userAgent;
  const model = /Android [\d.]+; ([^;)]+)/.exec(ua)?.[1]?.trim();
  if (model && model !== "K") return model;
  return /Android/.test(ua) ? "Android phone" : /iPhone/.test(ua) ? "iPhone" : "Phone";
}

