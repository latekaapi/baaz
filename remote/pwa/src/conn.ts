// One paired Mac over the relay: a socket that reconnects, sealed frames
// both ways (spec §2.4), presence, and the Mac's list.
import { signal, type Signal } from "@preact/signals";
import { frameKeysFromBase, open, seal, type FrameKeys } from "./proto/seal";
import { decodeMac, MAX_VERSION, MIN_VERSION, PROTO, type ErrorCode, type MacMsg, type Op, type PhoneMsg } from "./proto/wire";
import { cachedList, cachedSession, keepList, keepSession } from "./cache";
import { applyList, reduceSess, type ListState, type SessState } from "./streams";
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

/** How a command ended: the Mac's ack, its refusal, or no answer. */
export type Outcome = { ok: true; result: unknown } | { ok: false; code: ErrorCode | "offline" | "timeout"; message: string };

const COMMAND_TIMEOUT_MS = 15_000;

export class MacLink {
  /** Sessions the phone follows, by id; null until the snapshot arrives. */
  private sessions = new Map<string, Signal<SessState | null>>();
  private watchers = new Map<string, number>();
  private pendingCmds = new Map<string, (o: Outcome) => void>();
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

  /** Loads what the phone kept from last time, then connects. */
  async begin(): Promise<void> {
    const kept = await cachedList(this.pairing.pair_id).catch(() => undefined);
    if (kept && !this.list.value) this.list.value = kept;
    this.start();
  }

  start(): void {
    this.stopped = false;
    const p = this.pairing;
    const ws = new WebSocket(`${p.relay}/v1/m/${p.mac_id}/phone/${p.pair_id}`, ["baaz-relay.1", `bearer.${p.token}`]);
    this.ws = ws;
    ws.onopen = () => {
      this.connected.value = true;
      this.retry = 500;
      void this.catchUp();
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

  /** A session's state, following it while anything watches. Call the returned function to stop. */
  watch(sid: string): { state: Signal<SessState | null>; stop: () => void } {
    let state = this.sessions.get(sid);
    if (!state) {
      const fresh = signal<SessState | null>(null);
      this.sessions.set(sid, (state = fresh));
      // What the phone kept, until the Mac answers (or for good, while it sleeps).
      void cachedSession(this.pairing.pair_id, sid).then((kept) => {
        if (kept && !fresh.value) fresh.value = kept;
      });
    }
    const n = (this.watchers.get(sid) ?? 0) + 1;
    this.watchers.set(sid, n);
    if (n === 1) void this.subscribe(sid);
    let stopped = false;
    return {
      state,
      stop: () => {
        if (stopped) return;
        stopped = true;
        const left = (this.watchers.get(sid) ?? 1) - 1;
        this.watchers.set(sid, left);
        if (left === 0) void this.send({ t: "unsubscribe", sid });
      },
    };
  }

  private subscribe(sid: string): Promise<boolean> {
    const s = this.sessions.get(sid)?.value;
    return this.send({ t: "subscribe", sid, have: s && s.missing === 0 ? { epoch: s.epoch, sseq: s.sseq } : null });
  }

  /** Sends a command and waits for the Mac's ack or error. */
  async command(op: Op): Promise<Outcome> {
    const cmd_id = crypto.randomUUID();
    const done = new Promise<Outcome>((resolve) => {
      const timer = setTimeout(() => {
        this.pendingCmds.delete(cmd_id);
        resolve({ ok: false, code: "timeout", message: "Your Mac didn't answer." });
      }, COMMAND_TIMEOUT_MS);
      this.pendingCmds.set(cmd_id, (o) => {
        clearTimeout(timer);
        this.pendingCmds.delete(cmd_id);
        resolve(o);
      });
    });
    if (this.presence.value.online === false || !(await this.send({ t: "cmd", cmd_id, issued_at: Date.now(), ...op }))) {
      this.pendingCmds.get(cmd_id)?.({ ok: false, code: "offline", message: "Your Mac is offline." });
    }
    return done;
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

  /** Hello, then every followed session, each with what the phone holds. */
  private async catchUp(): Promise<void> {
    await this.hello();
    for (const [sid, n] of this.watchers) if (n > 0) await this.subscribe(sid);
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
      if (online && this.connected.value) void this.catchUp();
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
    if (msg.t === "sess_snapshot" || msg.t === "sess_delta") {
      const state = this.sessions.get(msg.sid);
      if (!state) return;
      const step = reduceSess(state.value, msg);
      state.value = step.state;
      if (step.state && step.state.missing === 0) void keepSession(this.pairing.pair_id, msg.sid, step.state);
      if (step.resubscribe) void this.subscribe(msg.sid);
      return;
    }
    if (msg.t === "diff_files" || msg.t === "diff_file") {
      this.pendingCmds.get(msg.req)?.({ ok: true, result: msg });
      return;
    }
    if (msg.t === "ack") {
      this.pendingCmds.get(msg.cmd_id)?.({ ok: true, result: msg.result });
      return;
    }
    if (msg.t === "error") {
      if (msg.cmd_id) this.pendingCmds.get(msg.cmd_id)?.({ ok: false, code: msg.code, message: msg.message });
      return;
    }
    if (msg.t === "list_snapshot") {
      const { stream_epoch: epoch, seq, rows, projects, providers } = msg;
      this.list.value = { epoch, seq, rows, projects, providers };
      void keepList(this.pairing.pair_id, this.list.value);
    } else if (msg.t === "list_delta") {
      const next = applyList(this.list.value, msg.stream_epoch, msg.seq, msg.ops);
      if (next === "gap") {
        this.list.value = null;
        void this.hello();
      } else if (next) {
        this.list.value = next;
        void keepList(this.pairing.pair_id, next);
      }
    }
  }
}
