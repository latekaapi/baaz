// The wire protocol baaz-remote/1 (spec §1.1), as the phone reads it. Mirrors
// crates/baaz-remote/src/wire.rs. Within /1 changes are additive only, so the
// decoder is lenient the same way serde is there: a missing field takes its
// default, an unknown `t` is {t:"unknown"}, an unknown block kind is a generic
// block with its title, an unknown op is {op:"unsupported"}, and an unknown
// enum value takes that enum's fallback.

export const PROTO = "baaz-remote/1";
export const MIN_VERSION = 1;
export const MAX_VERSION = 1;

export type RowState = "working" | "needs_you" | "done_unread" | "failed" | "idle";
export type Need = "approval" | "question" | "plan" | "other";
export type Role = "user" | "assistant";
export type ToolState = "pending" | "success" | "error" | "cancelled" | "running";
export type CardState = "pending" | "allowed" | "denied" | "cancelled";
export type AskKind = "approval" | "question" | "plan" | "other";
export type Answer = "once" | "this_session" | "always_here" | "deny" | "other";
export type ErrorCode =
  | "version" | "unknown_session" | "ask_settled" | "stale_command" | "duplicate"
  | "unsupported" | "folder_gone" | "mac_busy" | "bad_request";

export interface Have { epoch: number; seq: number }
export interface SessHave { epoch: number; sseq: number }

export interface Row {
  id: string; title: string; project_id: string | null; provider: string; state: RowState;
  need: Need | null; last_ask: string | null; updated: number; pinned: boolean; archived: boolean;
  /** Sent only when set (an older Mac sends none): readable is true when absent. */
  branch?: string; turns?: number; readable?: boolean; unread?: boolean;
}
/** `folder` and the counts come from a Mac that lists them; absent means unknown. */
export interface Project { id: string; name: string; folder?: string; sessions?: number; needs_you?: number; updated?: number }
export interface ProviderInfo { id: string; label: string; enabled: boolean; caps: string[]; models?: Choice[]; efforts?: string[]; modes?: Choice[] }

/** One pick: the id sent back, the label shown. */
export interface Choice { id: string; label: string }

/** A live session's settings and what each may change to; a list left out is a setting the phone cannot change. */
export interface Controls {
  models?: Choice[]; model: string | null;
  efforts?: string[]; effort: string | null;
  modes?: Choice[]; mode: string | null;
  plan: boolean | null;
}

export interface WireTool { verb: string; title: string; status: ToolState; output_tail: string }
export interface WireTodo { label: string; state: string }
export interface WireFileChange { path: string; kind: string; plus: number; minus: number }

export type WireBlock =
  | { kind: "text"; text: string }
  | { kind: "thinking"; text: string }
  | ({ kind: "tool" } & WireTool)
  | { kind: "tool_group"; summary: string; tools: WireTool[] }
  | { kind: "approval"; id: string; headline: string; detail: string; state: CardState }
  | { kind: "question"; id: string; prompt: string; choices: string[]; multi: boolean; answered: boolean }
  | { kind: "plan"; id: string; items: string[]; state: string }
  | { kind: "todo"; items: WireTodo[] }
  | { kind: "error"; title: string; detail: string }
  | { kind: "marker"; text: string }
  | { kind: "file_changes"; files: WireFileChange[] }
  | { kind: "goal"; objective: string; status: string }
  | { kind: "generic"; title: string };

export interface WireTurn {
  id: string; role: Role; at: number | null; finished: boolean; failed: boolean; truncated: boolean; blocks: WireBlock[];
}

export interface AskOption { answer: Answer; choice: string }
export interface AskChoice { label: string }
export interface Ask {
  id: string; kind: AskKind; headline: string; detail: string; options: AskOption[]; choices: AskChoice[]; multi: boolean;
}

export interface SessHeader {
  title: string; provider: string; model: string; mode: string; plan: boolean;
  cwd_name: string; branch: string | null; busy: boolean;
  /** Absent for a session that is only kept: it must wake first. */
  controls?: Controls;
}

export type ListOp =
  | { op: "row_upsert"; row: Row }
  | { op: "row_removed"; id: string }
  | { op: "projects"; projects: Project[] }
  | { op: "providers"; providers: ProviderInfo[] }
  | { op: "unsupported" };
export type SessOp =
  | { op: "turn_upsert"; turn: WireTurn; index?: number }
  | { op: "turn_removed"; id: string }
  | ({ op: "header" } & SessHeader)
  | { op: "asks"; asks: Ask[] }
  | { op: "unsupported" };

export interface DiffLine { k: string; text: string }
export interface DiffHunk { header: string; lines: DiffLine[] }

export type MacMsg =
  | { t: "hello"; proto: string; min: number; max: number; mac: { name: string; baaz_version: string }; stream_epoch: number; list_seq: number; now: number; features?: string[] }
  | { t: "list_snapshot"; stream_epoch: number; seq: number; part: number; parts: number; rows: Row[]; projects: Project[]; providers: ProviderInfo[] }
  | { t: "list_delta"; stream_epoch: number; seq: number; ops: ListOp[] }
  | { t: "sess_snapshot"; sid: string; stream_epoch: number; sseq: number; header: SessHeader; part: number; parts: number; turns: WireTurn[]; asks: Ask[]; first?: number }
  | { t: "sess_delta"; sid: string; stream_epoch: number; sseq: number; ops: SessOp[] }
  | { t: "diff_files"; req: string; files: WireFileChange[] }
  | { t: "diff_file"; req: string; path: string; hunks: DiffHunk[] }
  | { t: "ack"; cmd_id: string; ok: boolean; result: unknown }
  | { t: "error"; cmd_id: string | null; code: ErrorCode; message: string }
  | { t: "sess_older"; req: string; sid: string; first: number; turns: WireTurn[] }
  | { t: "browse_page"; req: string; rows: Row[]; next: Cursor | null; total: number | null }
  | { t: "unknown" };

/** Where a browse page ended: its last row's activity and id. */
export interface Cursor { updated: number; id: string }

export type Op =
  | { op: "decide"; sid: string; ask_id: string; choice: string }
  | { op: "answer"; sid: string; ask_id: string; selected: number[] }
  | { op: "plan"; sid: string; ask_id: string; action: "accept" | "reject" }
  | { op: "send"; sid: string; text: string }
  | { op: "stop"; sid: string }
  | { op: "new_session"; project_id: string; provider: string; model: string | null; prompt: string; effort?: string; mode?: string }
  | { op: "set_model"; sid: string; model: string }
  | { op: "set_effort"; sid: string; effort: string }
  | { op: "set_mode"; sid: string; mode: string }
  | { op: "set_plan"; sid: string; on: boolean }
  | { op: "rename"; sid: string; name: string }
  | { op: "archive"; sid: string }
  | { op: "unarchive"; sid: string }
  | { op: "move"; sid: string; project_id: string }
  | { op: "diff_files"; sid: string; turn_id: string | null }
  | { op: "diff_file"; sid: string; turn_id: string | null; path: string };

export type Cmd = { t: "cmd"; cmd_id: string; issued_at: number } & Op;

export type PhoneMsg =
  | { t: "hello"; proto: string; min: number; max: number; device: { name: string; build?: string }; have: { list: Have | null } }
  | { t: "subscribe"; sid: string; have: SessHave | null; tail?: number }
  | { t: "older"; req: string; sid: string; before: number; limit: number }
  | { t: "unsubscribe"; sid: string }
  | Cmd
  | { t: "push_sub"; endpoint: string; p256dh: string; auth: string }
  | { t: "bye" }
  | { t: "browse"; req: string; project_id: string | null; archived: boolean; query: string | null; after: Cursor | null; limit: number };

// ---- lenient reading ----

type Json = Record<string, unknown>;
const obj = (v: unknown): Json => (typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Json) : {});
const str = (v: unknown): string => (typeof v === "string" ? v : "");
const optStr = (v: unknown): string | null => (typeof v === "string" ? v : null);
const num = (v: unknown): number => (typeof v === "number" && Number.isFinite(v) ? v : 0);
/**
 * A stream epoch or seq: an integer JavaScript holds exactly (the Mac keeps
 * epochs within 53 bits). Anything else reads as 0, which no stream uses, so
 * the phone re-subscribes for a snapshot instead of echoing a rounded value.
 */
const exact = (v: unknown): number => (typeof v === "number" && Number.isSafeInteger(v) && v >= 0 ? v : 0);
const bool = (v: unknown): boolean => v === true;
const arr = <T>(v: unknown, f: (x: unknown) => T): T[] => (Array.isArray(v) ? v.map(f) : []);
function oneOf<T extends string>(v: unknown, values: readonly T[], fallback: T): T {
  return values.includes(v as T) ? (v as T) : fallback;
}

const ROW_STATES = ["working", "needs_you", "done_unread", "failed", "idle"] as const;
const NEEDS = ["approval", "question", "plan", "other"] as const;
const ROLES = ["user", "assistant"] as const;
const TOOL_STATES = ["pending", "success", "error", "cancelled", "running"] as const;
const CARD_STATES = ["pending", "allowed", "denied", "cancelled"] as const;
const ASK_KINDS = ["approval", "question", "plan", "other"] as const;
const ANSWERS = ["once", "this_session", "always_here", "deny", "other"] as const;
const ERROR_CODES = ["version", "unknown_session", "ask_settled", "stale_command", "duplicate", "unsupported", "folder_gone", "mac_busy", "bad_request"] as const;

function row(v: unknown): Row {
  const o = obj(v);
  return {
    id: str(o.id), title: str(o.title), project_id: optStr(o.project_id), provider: str(o.provider),
    state: oneOf(o.state, ROW_STATES, "idle"), need: o.need == null ? null : oneOf(o.need, NEEDS, "other"),
    last_ask: optStr(o.last_ask), updated: num(o.updated), pinned: bool(o.pinned), archived: bool(o.archived),
    ...(typeof o.branch === "string" ? { branch: o.branch } : {}),
    ...(o.turns !== undefined ? { turns: num(o.turns) } : {}),
    ...(o.readable !== undefined ? { readable: bool(o.readable) } : {}),
    ...(o.unread !== undefined ? { unread: bool(o.unread) } : {}),
  };
}

function project(v: unknown): Project {
  const o = obj(v);
  return {
    id: str(o.id), name: str(o.name),
    ...(typeof o.folder === "string" ? { folder: o.folder } : {}),
    ...(o.sessions !== undefined ? { sessions: num(o.sessions) } : {}),
    ...(o.needs_you !== undefined ? { needs_you: num(o.needs_you) } : {}),
    ...(o.updated !== undefined ? { updated: num(o.updated) } : {}),
  };
}

function tool(v: unknown): WireTool {
  const o = obj(v);
  return { verb: str(o.verb), title: str(o.title), status: oneOf(o.status, TOOL_STATES, "running"), output_tail: str(o.output_tail) };
}

function fileChange(v: unknown): WireFileChange {
  const o = obj(v);
  return { path: str(o.path), kind: str(o.kind), plus: num(o.plus), minus: num(o.minus) };
}

function block(v: unknown): WireBlock {
  const o = obj(v);
  switch (o.kind) {
    case "text": return { kind: "text", text: str(o.text) };
    case "thinking": return { kind: "thinking", text: str(o.text) };
    case "tool": return { kind: "tool", ...tool(o) };
    case "tool_group": return { kind: "tool_group", summary: str(o.summary), tools: arr(o.tools, tool) };
    case "approval": return { kind: "approval", id: str(o.id), headline: str(o.headline), detail: str(o.detail), state: oneOf(o.state, CARD_STATES, "cancelled") };
    case "question": return { kind: "question", id: str(o.id), prompt: str(o.prompt), choices: arr(o.choices, str), multi: bool(o.multi), answered: bool(o.answered) };
    case "plan": return { kind: "plan", id: str(o.id), items: arr(o.items, str), state: str(o.state) };
    case "todo": return { kind: "todo", items: arr(o.items, (i) => ({ label: str(obj(i).label), state: str(obj(i).state) })) };
    case "error": return { kind: "error", title: str(o.title), detail: str(o.detail) };
    case "marker": return { kind: "marker", text: str(o.text) };
    case "file_changes": return { kind: "file_changes", files: arr(o.files, fileChange) };
    case "goal": return { kind: "goal", objective: str(o.objective), status: str(o.status) };
    default: return { kind: "generic", title: str(o.title) };
  }
}

function turn(v: unknown): WireTurn {
  const o = obj(v);
  return {
    id: str(o.id), role: oneOf(o.role, ROLES, "assistant"), at: typeof o.at === "number" ? o.at : null, finished: bool(o.finished),
    failed: bool(o.failed), truncated: bool(o.truncated), blocks: arr(o.blocks, block),
  };
}

function ask(v: unknown): Ask {
  const o = obj(v);
  return {
    id: str(o.id), kind: oneOf(o.kind, ASK_KINDS, "approval"), headline: str(o.headline), detail: str(o.detail),
    options: arr(o.options, (x) => ({ answer: oneOf(obj(x).answer, ANSWERS, "other"), choice: str(obj(x).choice) })),
    choices: arr(o.choices, (c) => ({ label: str(obj(c).label) })), multi: bool(o.multi),
  };
}

function header(v: unknown): SessHeader {
  const o = obj(v);
  return {
    title: str(o.title), provider: str(o.provider), model: str(o.model), mode: str(o.mode), plan: bool(o.plan),
    cwd_name: str(o.cwd_name), branch: optStr(o.branch), busy: bool(o.busy),
    ...(o.controls != null ? { controls: controls(o.controls) } : {}),
  };
}

const choice = (v: unknown): Choice => ({ id: str(obj(v).id), label: str(obj(v).label) });

function controls(v: unknown): Controls {
  const o = obj(v);
  return {
    ...(Array.isArray(o.models) ? { models: arr(o.models, choice) } : {}),
    model: optStr(o.model),
    ...(Array.isArray(o.efforts) ? { efforts: arr(o.efforts, str) } : {}),
    effort: optStr(o.effort),
    ...(Array.isArray(o.modes) ? { modes: arr(o.modes, choice) } : {}),
    mode: optStr(o.mode),
    plan: typeof o.plan === "boolean" ? o.plan : null,
  };
}

function providerInfo(p: unknown): ProviderInfo {
  const x = obj(p);
  return {
    id: str(x.id), label: str(x.label), enabled: bool(x.enabled), caps: arr(x.caps, str),
    ...(Array.isArray(x.models) ? { models: arr(x.models, choice) } : {}),
    ...(Array.isArray(x.efforts) ? { efforts: arr(x.efforts, str) } : {}),
    ...(Array.isArray(x.modes) ? { modes: arr(x.modes, choice) } : {}),
  };
}

function listOp(v: unknown): ListOp {
  const o = obj(v);
  if (o.op === "row_upsert") return { op: "row_upsert", row: row(o.row) };
  if (o.op === "row_removed") return { op: "row_removed", id: str(o.id) };
  if (o.op === "projects") return { op: "projects", projects: arr(o.projects, project) };
  if (o.op === "providers") return { op: "providers", providers: arr(o.providers, providerInfo) };
  return { op: "unsupported" };
}

function sessOp(v: unknown): SessOp {
  const o = obj(v);
  switch (o.op) {
    case "turn_upsert": return { op: "turn_upsert", turn: turn(o.turn), ...(o.index != null ? { index: num(o.index) } : {}) };
    case "turn_removed": return { op: "turn_removed", id: str(o.id) };
    case "header": return { op: "header", ...header(o) };
    case "asks": return { op: "asks", asks: arr(o.asks, ask) };
    default: return { op: "unsupported" };
  }
}

/** One message from the Mac; never throws on a well-formed JSON object. */
export function decodeMac(v: unknown): MacMsg {
  const o = obj(v);
  switch (o.t) {
    case "hello": {
      const mac = obj(o.mac);
      return {
        t: "hello", proto: str(o.proto), min: num(o.min), max: num(o.max),
        mac: { name: str(mac.name), baaz_version: str(mac.baaz_version) },
        stream_epoch: exact(o.stream_epoch), list_seq: exact(o.list_seq), now: num(o.now),
        ...(Array.isArray(o.features) ? { features: arr(o.features, str) } : {}),
      };
    }
    case "list_snapshot":
      return {
        // An older Mac sends the list in one piece, with no part fields.
        t: "list_snapshot", stream_epoch: exact(o.stream_epoch), seq: exact(o.seq), part: o.part === undefined ? 0 : num(o.part), parts: o.parts === undefined ? 1 : Math.max(1, num(o.parts)), rows: arr(o.rows, row),
        projects: arr(o.projects, project),
        providers: arr(o.providers, providerInfo),
      };
    case "list_delta": return { t: "list_delta", stream_epoch: exact(o.stream_epoch), seq: exact(o.seq), ops: arr(o.ops, listOp) };
    case "sess_snapshot":
      return {
        t: "sess_snapshot", sid: str(o.sid), stream_epoch: exact(o.stream_epoch), sseq: exact(o.sseq), header: header(o.header),
        part: num(o.part), parts: num(o.parts) || 1, turns: arr(o.turns, turn), asks: arr(o.asks, ask),
        ...(o.first !== undefined ? { first: num(o.first) } : {}),
      };
    case "sess_older": return { t: "sess_older", req: str(o.req), sid: str(o.sid), first: num(o.first), turns: arr(o.turns, turn) };
    case "sess_delta": return { t: "sess_delta", sid: str(o.sid), stream_epoch: exact(o.stream_epoch), sseq: exact(o.sseq), ops: arr(o.ops, sessOp) };
    case "diff_files": return { t: "diff_files", req: str(o.req), files: arr(o.files, fileChange) };
    case "diff_file":
      return {
        t: "diff_file", req: str(o.req), path: str(o.path),
        hunks: arr(o.hunks, (h) => ({ header: str(obj(h).header), lines: arr(obj(h).lines, (l) => ({ k: str(obj(l).k), text: str(obj(l).text) })) })),
      };
    case "ack": return { t: "ack", cmd_id: str(o.cmd_id), ok: bool(o.ok), result: o.result ?? null };
    case "error": return { t: "error", cmd_id: optStr(o.cmd_id), code: oneOf(o.code, ERROR_CODES, "bad_request"), message: str(o.message) };
    case "browse_page": {
      const next = o.next == null ? null : obj(o.next);
      return {
        t: "browse_page", req: str(o.req), rows: arr(o.rows, row),
        next: next ? { updated: num(next.updated), id: str(next.id) } : null,
        total: o.total == null ? null : num(o.total),
      };
    }
    default: return { t: "unknown" };
  }
}

/** The version both sides speak, or null when the ranges do not meet. */
export function negotiate(min: number, max: number): number | null {
  const lo = Math.max(min, MIN_VERSION);
  const hi = Math.min(max, MAX_VERSION);
  return lo <= hi ? hi : null;
}
