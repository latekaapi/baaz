// Following the Mac's streams (spec §1.3): a snapshot, then deltas in seq
// order. A delta from another epoch, or one that skips a seq, is a gap: the
// phone drops what it holds and asks for a fresh snapshot. Pure, so the
// reducers are tested without a socket.
import type { Ask, ListOp, MacMsg, ProviderInfo, Project, Row, SessHeader, SessOp, WireTurn } from "./proto/wire";

export type Step = "apply" | "stale" | "gap";

/** Where a delta at (`epoch`, `seq`) stands against what the phone holds. */
export function follow(have: { epoch: number; seq: number } | null, epoch: number, seq: number): Step {
  if (!have || epoch !== have.epoch) return "gap";
  if (seq <= have.seq) return "stale";
  return seq === have.seq + 1 ? "apply" : "gap";
}

export interface ListState {
  epoch: number;
  seq: number;
  rows: Row[];
  projects: Project[];
  providers: ProviderInfo[];
}

/** A list snapshot still arriving: its parts so far. */
export interface PendingList {
  state: ListState;
  next: number;
  parts: number;
}

/**
 * One part of a list snapshot taken in: `done` is the whole list once the
 * last part is in. A part that does not follow (a new snapshot started)
 * starts over from it.
 */
export function gatherList(pending: PendingList | null, msg: Extract<MacMsg, { t: "list_snapshot" }>): { pending: PendingList | null; done: ListState | null } {
  const { stream_epoch: epoch, seq, rows, projects, providers } = msg;
  const part = msg.part ?? 0;
  const parts = msg.parts ?? 1;
  const follows = pending && part === pending.next && pending.state.epoch === epoch && pending.state.seq === seq;
  if (!follows && part !== 0) return { pending: null, done: null };
  const state: ListState = follows
    ? { ...pending.state, rows: [...pending.state.rows, ...rows], projects: projects.length ? projects : pending.state.projects, providers: providers.length ? providers : pending.state.providers }
    : { epoch, seq, rows, projects, providers };
  return part + 1 >= parts ? { pending: null, done: state } : { pending: { state, next: part + 1, parts }, done: null };
}

/** A list delta applied, or `gap` when the phone must re-subscribe. */
export function applyList(list: ListState | null, epoch: number, seq: number, ops: ListOp[]): ListState | "gap" | null {
  const step = follow(list && { epoch: list.epoch, seq: list.seq }, epoch, seq);
  if (step === "gap") return "gap";
  if (step === "stale" || !list) return list;
  let rows = list.rows;
  let projects = list.projects;
  let providers = list.providers;
  for (const op of ops) {
    if (op.op === "row_upsert") rows = [...rows.filter((r) => r.id !== op.row.id), op.row];
    else if (op.op === "row_removed") rows = rows.filter((r) => r.id !== op.id);
    else if (op.op === "projects") projects = op.projects;
    else if (op.op === "providers") providers = op.providers;
  }
  return { ...list, seq, rows, projects, providers };
}

export interface SessState {
  epoch: number;
  sseq: number;
  header: SessHeader;
  turns: WireTurn[];
  asks: Ask[];
  /** Snapshot parts still to come; the view waits until 0. */
  missing: number;
  /** The session-wide index of `turns[0]`: 0 when nothing older is left. */
  first: number;
}

/** A session delta applied, or `gap` when the phone must re-subscribe. */
export function applySess(sess: SessState | null, epoch: number, sseq: number, ops: SessOp[]): SessState | "gap" | null {
  const step = follow(sess && { epoch: sess.epoch, seq: sess.sseq }, epoch, sseq);
  if (step === "gap") return "gap";
  if (step === "stale" || !sess) return sess;
  let { header, turns, asks } = sess;
  for (const op of ops) {
    switch (op.op) {
      case "turn_upsert": {
        const at = turns.findIndex((t) => t.id === op.turn.id);
        if (at >= 0) {
          turns = turns.map((t, i) => (i === at ? op.turn : t));
        } else if (op.index === undefined) {
          turns = [...turns, op.turn];
        } else if (op.index >= sess.first) {
          // Placed where the Mac has it; a turn older than the first one
          // held was never loaded here, so it is not news.
          const place = Math.min(op.index - sess.first, turns.length);
          turns = [...turns.slice(0, place), op.turn, ...turns.slice(place)];
        }
        break;
      }
      case "turn_removed":
        turns = turns.filter((t) => t.id !== op.id);
        break;
      case "header": {
        const { op: _, ...next } = op;
        header = next;
        break;
      }
      case "asks":
        asks = op.asks;
        break;
    }
  }
  return { ...sess, sseq, header, turns, asks };
}


/** What the phone does after a session message: keep its state, and maybe re-subscribe from scratch. */
export interface SessStep {
  state: SessState | null;
  resubscribe: boolean;
}

/**
 * One session's stream: snapshot parts gather into a state (part 0 brings
 * the header and asks), deltas apply in order, and a gap drops the state
 * and asks for a fresh snapshot.
 */
export function reduceSess(state: SessState | null, msg: MacMsg): SessStep {
  if (msg.t === "sess_snapshot") {
    if (msg.part === 0 || !state || state.epoch !== msg.stream_epoch || state.sseq !== msg.sseq) {
      const fresh: SessState = { epoch: msg.stream_epoch, sseq: msg.sseq, header: msg.header, turns: msg.turns, asks: msg.asks, missing: msg.parts - 1, first: msg.first ?? 0 };
      // A later part without its first: wait for a whole snapshot.
      if (msg.part !== 0) return { state: null, resubscribe: true };
      return { state: fresh, resubscribe: false };
    }
    return { state: { ...state, turns: [...state.turns, ...msg.turns], missing: Math.max(0, state.missing - 1) }, resubscribe: false };
  }
  if (msg.t === "sess_delta") {
    if (state && state.missing > 0) return { state: null, resubscribe: true };
    const next = applySess(state, msg.stream_epoch, msg.sseq, msg.ops);
    if (next === "gap") return { state: null, resubscribe: true };
    return { state: next, resubscribe: false };
  }
  return { state, resubscribe: false };
}

/**
 * Older turns put in front of the ones held, when they end where the held
 * ones start; any other page (a stale answer, a session that changed under
 * it) is dropped, and the phone asks again from its own `first`.
 */
export function prependOlder(state: SessState, msg: Extract<MacMsg, { t: "sess_older" }>): SessState {
  if (msg.first + msg.turns.length !== state.first || msg.turns.length === 0) return state;
  const held = new Set(state.turns.map((t) => t.id));
  return { ...state, first: msg.first, turns: [...msg.turns.filter((t) => !held.has(t.id)), ...state.turns] };
}
