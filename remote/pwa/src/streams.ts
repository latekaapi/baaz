// Following the Mac's streams (spec §1.3): a snapshot, then deltas in seq
// order. A delta from another epoch, or one that skips a seq, is a gap: the
// phone drops what it holds and asks for a fresh snapshot. Pure, so the
// reducers are tested without a socket.
import type { Ask, ListOp, ProviderInfo, Project, Row, SessHeader, SessOp, WireTurn } from "./proto/wire";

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

/** A list delta applied, or `gap` when the phone must re-subscribe. */
export function applyList(list: ListState | null, epoch: number, seq: number, ops: ListOp[]): ListState | "gap" | null {
  const step = follow(list && { epoch: list.epoch, seq: list.seq }, epoch, seq);
  if (step === "gap") return "gap";
  if (step === "stale" || !list) return list;
  let rows = list.rows;
  for (const op of ops) {
    if (op.op === "row_upsert") rows = [...rows.filter((r) => r.id !== op.row.id), op.row];
    else if (op.op === "row_removed") rows = rows.filter((r) => r.id !== op.id);
  }
  return { ...list, seq, rows };
}

export interface SessState {
  epoch: number;
  sseq: number;
  header: SessHeader;
  turns: WireTurn[];
  asks: Ask[];
  /** Snapshot parts still to come; the view waits until 0. */
  missing: number;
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
        turns = at < 0 ? [...turns, op.turn] : turns.map((t, i) => (i === at ? op.turn : t));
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
