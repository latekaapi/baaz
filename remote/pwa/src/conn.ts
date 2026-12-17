// One paired Mac over the relay: a socket that reconnects, sealed frames
// both ways (spec §2.4), presence, and the Mac's list.
import { ownBuild } from "./buildhash";
import { effect, signal, type Signal } from "@preact/signals";
import { frameKeysFromBase, open, seal, type FrameKeys } from "./proto/seal";
import { decodeMac, MAX_VERSION, MIN_VERSION, PROTO, type Cursor, type ErrorCode, type MacMsg, type Op, type PhoneMsg, type Row } from "./proto/wire";
import { cachedBrowse, cachedList, cachedSession, keepBrowse, keepList, keepSession, readSkew, readWindow, writeSkew, writeWindow } from "./cache";
import { browserPush, pushSubscription, type PushEnv } from "./pushsub";
import { ReplayWindow, senderEpoch } from "./proto/replay";
import { applyList, gatherList, prependOlder, reduceSess, type ListState, type PendingList, type SessState } from "./streams";
import { readCache, writeCache, type Pairing } from "./store";

const readCacheText = (key: string) => readCache<string>(key).catch(() => undefined);
const writeCacheText = (key: string, value: string) => writeCache(key, value).catch(() => undefined);

export interface Presence {
  /** null until the relay has said. */
  online: boolean | null;
  lastSeen: number | null;
}

const enc = new TextEncoder();
const dec = new TextDecoder();

/** How a command ended: the Mac's ack, its refusal, or no answer. */
export type Outcome = { ok: true; result: unknown } | { ok: false; code: ErrorCode | "offline" | "timeout" | "failed" | "unlock"; message: string };

/** The relay closes a removed phone's socket with this code (spec §2.5). */
export const CLOSE_REMOVED = 4401;

const COMMAND_TIMEOUT_MS = 15_000;
/** Turns a session opens with, and each older page asks for. */
export const PAGE_TURNS = 30;

/** What a Browse asks for: a project's sessions (or every one), archived or not, matching a query, after a cursor. */
export interface BrowseAsk { project_id: string | null; archived: boolean; query: string | null; after: Cursor | null }
export interface BrowseResult { rows: Row[]; next: Cursor | null; total: number | null; /** Read from what the phone saved: the Mac didn't answer. */ saved?: boolean }

export class MacLink {
  /** Sessions the phone follows, by id; null until the snapshot arrives. */
  private sessions = new Map<string, Signal<SessState | null>>();
  private watchers = new Map<string, number>();
  private pendingCmds = new Map<string, (o: Outcome) => void>();
  /** Browse and older requests waiting on their page, by req. */
  private pendingReqs = new Map<string, (msg: MacMsg | null) => void>();
  /** Sessions with an older page on its way: one at a time each. */
  private paging = new Set<string>();
  /** What the Mac serves beyond the first protocol (`browse`, `older`, `controls`, `manage`), from its hello. */
  readonly features = signal<string[]>([]);
  /** Whether the Mac has said hello on this connection: requests wait for it. */
  readonly greeted = signal(false);
  readonly presence = signal<Presence>({ online: null, lastSeen: null });
  readonly list = signal<ListState | null>(null);
  /** A list snapshot whose parts are still arriving. */
  private pendingList: PendingList | null = null;
  /** Whether the socket to the relay is open. */
  readonly connected = signal(false);
  /** The last try to reach the relay failed before it opened: the relay, not the Mac, is out of reach. */
  readonly relayDown = signal(false);
  private ws: WebSocket | null = null;
  private keys: Promise<FrameKeys>;
  private epoch = senderEpoch(Date.now());
  private ctr = 0;
  /** The Mac's frames taken so far, kept so a reload cannot be replayed into. */
  private window = new ReplayWindow();
  /** The Mac's clock minus this phone's (ms), from its hello. */
  private skew = 0;
  /** Frames from the relay, handled one at a time, in order. */
  private inbox: Promise<void> = Promise.resolve();
  /** Set when the Mac removed this phone: the link stops for good. */
  readonly removed = signal(false);
  private retry = 500;
  private stopped = false;
  private listeners = new Set<(msg: MacMsg) => void>();

  constructor(
    readonly pairing: Pairing,
    private push: PushEnv = browserPush,
  ) {
    this.keys = frameKeysFromBase(pairing.base, pairing.pair_id);
  }

  get macId(): string {
    return this.pairing.mac_id;
  }

  /** Loads what the phone kept from last time, then connects. */
  async begin(): Promise<void> {
    const id = this.pairing.pair_id;
    const [kept, window, skew] = await Promise.all([cachedList(this.pairing), readWindow(id), readSkew(id)].map((p) => p.catch(() => undefined)));
    if (kept && !this.list.value) this.list.value = kept as ListState;
    if (window) this.window = new ReplayWindow(window as ConstructorParameters<typeof ReplayWindow>[0]);
    if (typeof skew === "number") {
      this.skew = skew;
      this.epoch = senderEpoch(this.now());
    }
    this.start();
  }

  /** Now on the Mac's clock (ms). */
  now(): number {
    return Date.now() + this.skew;
  }

  start(): void {
    this.stopped = false;
    const p = this.pairing;
    const ws = new WebSocket(`${p.relay}/v1/m/${p.mac_id}/phone/${p.pair_id}`, ["baaz-relay.1", `bearer.${p.token}`]);
    this.ws = ws;
    let opened = false;
    ws.onopen = () => {
      opened = true;
      this.connected.value = true;
      this.relayDown.value = false;
      this.retry = 500;
      void this.catchUp();
    };
    ws.onmessage = (e) => {
      const text = String(e.data);
      this.inbox = this.inbox.then(() => this.receive(text)).catch(() => undefined);
    };
    ws.onclose = (e) => {
      this.connected.value = false;
      if (!opened) this.relayDown.value = true;
      this.greeted.value = false;
      if (this.ws === ws) this.ws = null;
      if (e.code === CLOSE_REMOVED) {
        this.stopped = true;
        this.removed.value = true;
        return;
      }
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
      void cachedSession(this.pairing, sid).then((kept) => {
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
    // Only the newest turns at first; older ones as the person scrolls up. A
    // Mac without paging ignores `tail` and sends the whole session.
    return this.send({ t: "subscribe", sid, have: s && s.missing === 0 ? { epoch: s.epoch, sseq: s.sseq } : null, tail: PAGE_TURNS });
  }

  /** One request with its own reply (`browse_page`, `sess_older`), or null when the Mac is unreachable or silent. */
  private async request(msg: PhoneMsg & { req: string }): Promise<MacMsg | null> {
    // A screen opened cold asks before the link is up: wait for the Mac's hello, a while.
    if (!this.greeted.value && !(await this.greeting(COMMAND_TIMEOUT_MS))) return null;
    return new Promise((resolve) => {
      const timer = setTimeout(() => done(null), COMMAND_TIMEOUT_MS);
      const done = (reply: MacMsg | null) => {
        clearTimeout(timer);
        this.pendingReqs.delete(msg.req);
        resolve(reply);
      };
      this.pendingReqs.set(msg.req, done);
      void this.send(msg).then((sent) => {
        if (!sent) done(null);
      });
    });
  }

  /** True once the Mac has said hello; false if it does not within `ms`, or is known asleep, or the relay is out of reach. */
  private greeting(ms: number): Promise<boolean> {
    if (this.greeted.value) return Promise.resolve(true);
    return new Promise((resolve) => {
      let settled = false;
      const finish = (ok: boolean) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        queueMicrotask(() => stop());
        resolve(ok);
      };
      const timer = setTimeout(() => finish(false), ms);
      const stop = effect(() => {
        if (this.greeted.value) finish(true);
        else if (this.presence.value.online === false || this.relayDown.value) finish(false);
      });
    });
  }

  /** One page of sessions: newest first, or the best matches for a query. Null when the Mac didn't answer. */
  async browse(ask: BrowseAsk, limit = 50): Promise<BrowseResult | null> {
    // A first page is saved (a project's, not a search's) to show while the Mac sleeps.
    const first = ask.after === null && ask.query === null;
    const reply = this.presence.value.online === false ? null : await this.request({ t: "browse", req: crypto.randomUUID(), ...ask, limit });
    if (reply?.t === "browse_page") {
      const page = { rows: reply.rows, next: reply.next, total: reply.total };
      if (first) void keepBrowse(this.pairing, ask, page).catch(() => undefined);
      return page;
    }
    const kept = first ? await cachedBrowse<BrowseResult>(this.pairing, ask).catch(() => undefined) : undefined;
    return kept ? { ...kept, next: null, saved: true } : null;
  }

  /** Whether a followed session has older turns the phone has not read. */
  hasOlder(sid: string): boolean {
    return (this.sessions.get(sid)?.value?.first ?? 0) > 0;
  }

  /** Reads the page of turns before the ones held, and puts it in front. False when there was nothing to read or no answer. */
  async older(sid: string): Promise<boolean> {
    const state = this.sessions.get(sid);
    const first = state?.value?.first ?? 0;
    if (!state || first === 0 || this.paging.has(sid)) return false;
    this.paging.add(sid);
    try {
      const reply = await this.request({ t: "older", req: crypto.randomUUID(), sid, before: first, limit: PAGE_TURNS });
      if (reply?.t !== "sess_older" || !state.value) return false;
      state.value = prependOlder(state.value, reply);
      return state.value.first < first;
    } finally {
      this.paging.delete(sid);
    }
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
    if (this.presence.value.online === false || !(await this.send({ t: "cmd", cmd_id, issued_at: this.now(), ...op }))) {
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

  /** Gives the Mac this phone's push subscription, once per subscription. */
  async offerPush(): Promise<void> {
    const sub = await pushSubscription(this.pairing.relay, this.push).catch(() => null);
    if (!sub) return;
    const key = `pushsub:${this.pairing.pair_id}`;
    if ((await readCacheText(key)) === sub.endpoint) return;
    if (await this.send({ t: "push_sub", ...sub })) await writeCacheText(key, sub.endpoint);
  }

  /** Hello, then every followed session, each with what the phone holds. */
  private async catchUp(): Promise<void> {
    await this.hello();
    for (const [sid, n] of this.watchers) if (n > 0) await this.subscribe(sid);
  }

  /** Hello, telling the Mac which list it already holds. */
  private async hello(): Promise<boolean> {
    const list = this.list.value;
    // The build hash, if it is ready soon; the Mac shows it on its Devices page.
    const build = await Promise.race([ownBuild(), new Promise<null>((r) => setTimeout(() => r(null), 1500))]);
    return this.send({
      t: "hello",
      proto: PROTO,
      min: MIN_VERSION,
      max: MAX_VERSION,
      device: { name: "phone", ...(build ? { build } : {}) },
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
    // A forged, misdirected or replayed frame is dropped unread; the window
    // is written before the frame is used.
    if (!opened.ok) return;
    if (!this.window.accept(opened.header.e, opened.header.c, Date.now())) return;
    await writeWindow(this.pairing.pair_id, this.window.state()).catch(() => undefined);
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
      if (step.state && step.state.missing === 0) void keepSession(this.pairing, msg.sid, step.state);
      if (step.resubscribe) void this.subscribe(msg.sid);
      return;
    }
    if (msg.t === "browse_page" || msg.t === "sess_older") {
      this.pendingReqs.get(msg.req)?.(msg);
      return;
    }
    if (msg.t === "diff_files" || msg.t === "diff_file") {
      this.pendingCmds.get(msg.req)?.({ ok: true, result: msg });
      return;
    }
    if (msg.t === "ack") {
      this.pendingCmds.get(msg.cmd_id)?.(msg.ok ? { ok: true, result: msg.result } : { ok: false, code: "failed", message: "Your Mac couldn't do that." });
      return;
    }
    if (msg.t === "hello") {
      this.skew = msg.now > 0 ? msg.now - Date.now() : 0;
      this.features.value = msg.features ?? [];
      this.greeted.value = true;
      void writeSkew(this.pairing.pair_id, this.skew).catch(() => undefined);
      void this.offerPush();
      return;
    }
    if (msg.t === "error") {
      if (msg.cmd_id) this.pendingCmds.get(msg.cmd_id)?.({ ok: false, code: msg.code, message: msg.message });
      return;
    }
    if (msg.t === "list_snapshot") {
      const step = gatherList(this.pendingList, msg);
      this.pendingList = step.pending;
      if (step.done) {
        this.list.value = step.done;
        void keepList(this.pairing, step.done);
      }
    } else if (msg.t === "list_delta") {
      const next = applyList(this.list.value, msg.stream_epoch, msg.seq, msg.ops);
      if (next === "gap") {
        this.list.value = null;
        void this.hello();
      } else if (next) {
        this.list.value = next;
        void keepList(this.pairing, next);
      }
    }
  }
}
