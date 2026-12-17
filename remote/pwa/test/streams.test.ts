// Following the Mac's streams: deltas apply in order, a gap drops the
// state and re-subscribes, snapshots arrive in parts.
import { describe, expect, it } from "vitest";
import { decodeMac, type MacMsg, type SessHeader, type WireTurn } from "../src/proto/wire";
import { applyList, follow, gatherList, prependOlder, reduceSess, type ListState, type SessState } from "../src/streams";

const header: SessHeader = { title: "T", provider: "codex", model: "", mode: "on_request", plan: false, cwd_name: "demo", branch: null, busy: false };
const turn = (id: string, text = id): WireTurn => ({ id, role: "assistant", at: null, finished: true, failed: false, truncated: false, blocks: [{ kind: "text", text }] });
const snapshot = (part: number, parts: number, turns: WireTurn[], sseq = 4, epoch = 9): MacMsg => ({
  t: "sess_snapshot", sid: "s", stream_epoch: epoch, sseq, header, part, parts, turns, asks: [],
});
const delta = (sseq: number, turns: WireTurn[], epoch = 9): MacMsg => ({
  t: "sess_delta", sid: "s", stream_epoch: epoch, sseq, ops: turns.map((t) => ({ op: "turn_upsert" as const, turn: t })),
});

describe("streams", () => {
  it("follow says apply, stale or gap", () => {
    expect(follow({ epoch: 1, seq: 3 }, 1, 4)).toBe("apply");
    expect(follow({ epoch: 1, seq: 3 }, 1, 3)).toBe("stale");
    expect(follow({ epoch: 1, seq: 3 }, 1, 5)).toBe("gap");
    expect(follow({ epoch: 1, seq: 3 }, 2, 4)).toBe("gap");
    expect(follow(null, 1, 1)).toBe("gap");
  });

  it("reducer_gap_resubscribes", () => {
    let step = reduceSess(null, snapshot(0, 1, [turn("a")]));
    expect(step).toMatchObject({ resubscribe: false, state: { sseq: 4, missing: 0 } });
    step = reduceSess(step.state, delta(5, [turn("b")]));
    expect(step.state?.turns.map((t) => t.id)).toEqual(["a", "b"]);
    // A replayed delta changes nothing.
    expect(reduceSess(step.state, delta(5, [turn("b", "again")])).state).toBe(step.state);
    // A skipped seq is a gap: drop everything and ask for a snapshot.
    expect(reduceSess(step.state, delta(7, [turn("c")]))).toEqual({ state: null, resubscribe: true });
    // So is a new epoch (the Mac restarted).
    expect(reduceSess(step.state, delta(6, [turn("c")], 10))).toEqual({ state: null, resubscribe: true });
    // And a delta with nothing to apply it to.
    expect(reduceSess(null, delta(6, [turn("c")]))).toEqual({ state: null, resubscribe: true });
  });

  it("gathers a snapshot's parts before taking deltas", () => {
    let step = reduceSess(null, snapshot(0, 3, [turn("a")]));
    expect(step.state?.missing).toBe(2);
    // A delta before the last part is a gap.
    expect(reduceSess(step.state, delta(5, [turn("x")])).resubscribe).toBe(true);
    step = reduceSess(step.state, snapshot(1, 3, [turn("b")]));
    step = reduceSess(step.state, snapshot(2, 3, [turn("c")]));
    expect(step.state).toMatchObject({ missing: 0, turns: [{ id: "a" }, { id: "b" }, { id: "c" }] });
    // A later part with no first part: wait for a whole snapshot.
    expect(reduceSess(null, snapshot(1, 3, [turn("b")]))).toEqual({ state: null, resubscribe: true });
  });

  it("list deltas upsert and remove rows; a gap is reported", () => {
    const list: ListState = { epoch: 1, seq: 2, rows: [], projects: [], providers: [] };
    const row = { id: "r", title: "R", project_id: null, provider: "codex", state: "working" as const, need: null, last_ask: null, updated: 1, pinned: false, archived: false };
    const added = applyList(list, 1, 3, [{ op: "row_upsert", row }]);
    expect(added !== "gap" && added?.rows).toEqual([row]);
    const removed = applyList(added as ListState, 1, 4, [{ op: "row_removed", id: "r" }]);
    const counted = applyList(removed as ListState, 1, 5, [{ op: "projects", projects: [{ id: "p", name: "P", sessions: 4 }] }]);
    expect((counted as ListState).projects).toEqual([{ id: "p", name: "P", sessions: 4 }]);
    expect(removed !== "gap" && removed?.rows).toEqual([]);
    expect(applyList(list, 1, 9, [])).toBe("gap");
  });

  it("a changed offer of providers reaches the list, as the Mac sends it", () => {
    const list: ListState = { epoch: 1, seq: 2, rows: [], projects: [], providers: [] };
    const codex = { id: "codex", label: "Codex", enabled: true, caps: ["models"], models: [{ id: "gpt-5", label: "GPT-5" }], efforts: ["low", "high"], modes: [] };
    const frame = { t: "list_delta", stream_epoch: 1, seq: 3, ops: [{ op: "providers", providers: [codex] }] };
    const parsed = decodeMac(frame);
    expect(parsed?.t === "list_delta" && parsed.ops[0]?.op).toBe("providers");
    const next = parsed?.t === "list_delta" ? applyList(list, 1, 3, parsed.ops) : null;
    expect(next !== "gap" && next?.providers.map((p) => p.models?.map((m) => m.id))).toEqual([["gpt-5"]]);
    expect(next !== "gap" && next?.providers[0]?.efforts).toEqual(["low", "high"]);
  });

  it("a list snapshot in parts is shown once every part is in", () => {
    const row = (id: string) => ({ id, title: id, project_id: null, provider: "codex", state: "idle" as const, need: null, last_ask: null, updated: 1, pinned: false, archived: false });
    const part = (n: number, parts: number, ids: string[], seq = 7) =>
      ({ t: "list_snapshot", stream_epoch: 9, seq, part: n, parts, rows: ids.map(row), projects: n === 0 ? [{ id: "p", name: "P" }] : [], providers: [] }) as Extract<MacMsg, { t: "list_snapshot" }>;
    let step = gatherList(null, part(0, 3, ["a", "b"]));
    expect(step.done).toBeNull();
    step = gatherList(step.pending, part(1, 3, ["c"]));
    expect(step.done).toBeNull();
    step = gatherList(step.pending, part(2, 3, ["d"]));
    expect(step.done?.rows.map((r) => r.id)).toEqual(["a", "b", "c", "d"]);
    expect(step.done?.projects).toEqual([{ id: "p", name: "P" }]);
    // One part (an older Mac sends no part fields): shown at once.
    const whole = { ...part(0, 1, ["x"]) } as Record<string, unknown>;
    delete whole.part;
    delete whole.parts;
    expect(gatherList(null, whole as Extract<MacMsg, { t: "list_snapshot" }>).done?.rows.map((r) => r.id)).toEqual(["x"]);
    // A newer snapshot starting over drops the unfinished one.
    step = gatherList(gatherList(null, part(0, 2, ["a"])).pending, part(0, 2, ["z"], 8));
    step = gatherList(step.pending, part(1, 2, ["y"], 8));
    expect(step.done?.rows.map((r) => r.id)).toEqual(["z", "y"]);
  });

  it("a tail holds its first index; upserts go where the Mac has them, old ones are not news", () => {
    const tail: MacMsg = { t: "sess_snapshot", sid: "s", stream_epoch: 9, sseq: 4, header, part: 0, parts: 1, turns: [turn("t45"), turn("t46"), turn("t47")], asks: [], first: 45 };
    let state = reduceSess(null, tail).state as SessState;
    expect(state.first).toBe(45);
    const upsert = (sseq: number, id: string, index: number): MacMsg => ({ t: "sess_delta", sid: "s", stream_epoch: 9, sseq, ops: [{ op: "turn_upsert", turn: turn(id, "edited"), index }] });
    // A changed turn below the first held is not appended as new.
    state = reduceSess(state, upsert(5, "t3", 3)).state as SessState;
    expect(state.turns.map((t) => t.id)).toEqual(["t45", "t46", "t47"]);
    // A turn drawn between two held ones lands between them.
    state = reduceSess(state, upsert(6, "t46b", 46)).state as SessState;
    expect(state.turns.map((t) => t.id)).toEqual(["t45", "t46b", "t46", "t47"]);
    // A new turn at the end, and an index past the end, append.
    state = reduceSess(state, upsert(7, "t99", 99)).state as SessState;
    expect(state.turns.map((t) => t.id).at(-1)).toBe("t99");
    // An old snapshot with no first starts at 0.
    expect((reduceSess(null, snapshot(0, 1, [turn("a")])).state as SessState).first).toBe(0);
  });

  it("older pages go in front only when they end where the held turns start", () => {
    const state = reduceSess(null, { t: "sess_snapshot", sid: "s", stream_epoch: 9, sseq: 4, header, part: 0, parts: 1, turns: [turn("t3"), turn("t4")], asks: [], first: 3 }).state as SessState;
    const page = (first: number, ids: string[]) => ({ t: "sess_older" as const, req: "o", sid: "s", first, turns: ids.map((id) => turn(id)) });
    const joined = prependOlder(state, page(0, ["t0", "t1", "t2"]));
    expect(joined.first).toBe(0);
    expect(joined.turns.map((t) => t.id)).toEqual(["t0", "t1", "t2", "t3", "t4"]);
    expect(prependOlder(state, page(0, ["t0", "t1"]))).toBe(state);
    expect(prependOlder(state, page(3, []))).toBe(state);
  });
});
