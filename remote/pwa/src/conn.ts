// One paired Mac over the relay: a socket that reconnects, sealed frames
// both ways (spec §2.4), presence, and the Mac's list.
import { signal } from "@preact/signals";
import { frameKeysFromBase, open, seal, type FrameKeys } from "./proto/seal";
import { decodeMac, MAX_VERSION, MIN_VERSION, PROTO, type MacMsg, type PhoneMsg } from "./proto/wire";
import { applyList, type ListState } from "./streams";
import type { Pairing } from "./store";

export interface Presence {
  /** null until the relay has said. */
  online: boolean | null;
  lastSeen: number | null;
}

const enc = new TextEncoder();
const dec = new TextDecoder();

/** This page's sender epoch: unix ms ‖ 16 random bits, as a decimal string. */
function senderEpoch(): string {
  const r = crypto.getRandomValues(new Uint16Array(1))[0]!;
  return ((BigInt(Date.now()) << 16n) | BigInt(r)).toString();
}

export class MacLink {
  readonly presence = signal<Presence>({ online: null, lastSeen: null });
  readonly list = signal<ListState | null>(null);
  /** Whether the socket to the relay is open. */
  readonly connected = signal(false);
  private ws: WebSocket | null = null;
  private keys: Promise<FrameKeys>;
  private epoch = senderEpoch();
  private ctr = 0;
  /** Highest counter seen per Mac sender epoch. */
  private seen = new Map<string, number>();
  private retry = 500;
  private stopped = false;
  private listeners = new Set<(msg: MacMsg) => void>();

  constructor(readonly pairing: Pairing) {
    this.keys = frameKeysFromBase(pairing.base, pairing.pair_id);
  }

  get macId(): string {
    return this.pairing.mac_id;
  }

  start(): void {
    this.stopped = false;
    const p = this.pairing;
    const ws = new WebSocket(`${p.relay}/v1/m/${p.mac_id}/phone/${p.pair_id}`, ["baaz-relay.1", `bearer.${p.token}`]);
    this.ws = ws;
    ws.onopen = () => {
      this.connected.value = true;
      this.retry = 500;
      void this.hello();
    };
    ws.onmessage = (e) => void this.receive(String(e.data));
    ws.onclose = () => {
      this.connected.value = false;
      if (this.ws === ws) this.ws = null;
      if (!this.stopped) setTimeout(() => this.start(), (this.retry = Math.min(this.retry * 2, 15_000)));
    };
  }

  stop(): void {
    this.stopped = true;
    this.ws?.close(1000);
  }

  /** Every message from the Mac, after the link has applied list changes. */
  listen(fn: (msg: MacMsg) => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  async send(msg: PhoneMsg): Promise<boolean> {
    const ws = this.ws;
    if (!ws || ws.readyState !== WebSocket.OPEN) return false;
    const frame = await seal(await this.keys, "p2m", this.epoch, ++this.ctr, enc.encode(JSON.stringify(msg)));
    ws.send(frame);
    return true;
  }

  /** Hello, telling the Mac which list it already holds. */
  private hello(): Promise<boolean> {
    const list = this.list.value;
    return this.send({
      t: "hello",
      proto: PROTO,
      min: MIN_VERSION,
      max: MAX_VERSION,
      device: { name: "phone" },
      have: { list: list ? { epoch: list.epoch, seq: list.seq } : null },
    });
  }

  private async receive(text: string): Promise<void> {
    let v: Record<string, unknown>;
    try {
      v = JSON.parse(text) as Record<string, unknown>;
    } catch {
      return;
    }
    if (v.t === "presence") {
      const online = v.mac_online === true;
      this.presence.value = { online, lastSeen: typeof v.last_seen === "number" ? v.last_seen : online ? null : this.presence.value.lastSeen };
      // The Mac came back: catch up from what the phone holds.
      if (online && this.connected.value) void this.hello();
      return;
    }
    if (v.t === "mac_offline") {
      this.presence.value = { ...this.presence.value, online: false };
      return;
    }
    if (typeof v.s !== "string") return;
    const opened = await open(await this.keys, "m2p", text);
    // A forged, misdirected or replayed frame is dropped unread.
    if (!opened.ok) return;
    const { e, c } = opened.header;
    if (c <= (this.seen.get(e) ?? 0)) return;
    this.seen.set(e, c);
    let msg: MacMsg;
    try {
      msg = decodeMac(JSON.parse(dec.decode(opened.plain)));
    } catch {
      return;
    }
    this.apply(msg);
    for (const fn of this.listeners) fn(msg);
  }

  private apply(msg: MacMsg): void {
    if (msg.t === "list_snapshot") {
      const { stream_epoch: epoch, seq, rows, projects, providers } = msg;
      this.list.value = { epoch, seq, rows, projects, providers };
    } else if (msg.t === "list_delta") {
      const next = applyList(this.list.value, msg.stream_epoch, msg.seq, msg.ops);
      if (next === "gap") {
        this.list.value = null;
        void this.hello();
      } else this.list.value = next;
    }
  }
}
