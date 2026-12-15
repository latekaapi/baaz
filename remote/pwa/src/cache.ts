// What the phone keeps to read while a Mac sleeps (spec §4.4): each Mac's
// last list, and the last 10 sessions opened (least recently opened go
// first), each at most 2 MB, so the whole stays near the 20 MB cap.
import type { ListState, SessState } from "./streams";
import { dropCache, readCache, writeCache } from "./store";

export const SESSIONS_KEPT = 10;
const SESSION_MAX_BYTES = 2 * 1024 * 1024;

const listKey = (pairId: string) => `list:${pairId}`;
const sessKey = (pairId: string, sid: string) => `sess:${pairId}:${sid}`;
const RECENT = "recent";

export const cachedList = (pairId: string) => readCache<ListState>(listKey(pairId));
export const cachedSession = (pairId: string, sid: string) => readCache<SessState>(sessKey(pairId, sid));

export function keepList(pairId: string, list: ListState): Promise<void> {
  return writeCache(listKey(pairId), list);
}

/** Session writes, one after another: each reads and rewrites the recent list. */
let chain: Promise<unknown> = Promise.resolve();
const queued = <T>(work: () => Promise<T>): Promise<T> => {
  const next = chain.then(work, work);
  chain = next.catch(() => undefined);
  return next;
};

/** The person opened this session: it becomes the most recent; the 11th most recent is dropped. */
export function markOpened(pairId: string, sid: string): Promise<void> {
  return queued(async () => {
    const key = sessKey(pairId, sid);
    const recent = ((await readCache<string[]>(RECENT)) ?? []).filter((k) => k !== key);
    recent.unshift(key);
    for (const old of recent.splice(SESSIONS_KEPT)) await dropCache(old);
    await writeCache(RECENT, recent);
  });
}

/** Keeps a session's latest state, if it is one of the sessions the person opened. */
export function keepSession(pairId: string, sid: string, state: SessState): Promise<void> {
  return queued(async () => {
    if (JSON.stringify(state).length > SESSION_MAX_BYTES) return;
    const key = sessKey(pairId, sid);
    if (!((await readCache<string[]>(RECENT)) ?? []).includes(key)) return;
    await writeCache(key, state);
  });
}

/** Set once a pairing is saved: if pairings later vanish, storage was evicted. */
const PAIRED_FLAG = "baaz.paired";
export const markPaired = () => localStorage.setItem(PAIRED_FLAG, "1");
export const wasPaired = () => localStorage.getItem(PAIRED_FLAG) === "1";
export const forgetPaired = () => localStorage.removeItem(PAIRED_FLAG);

/** The Mac's m2p replay window for a pairing (see proto/replay.ts). */
export const readWindow = (pairId: string) => readCache<[string, number][]>(`win:${pairId}`);
export const writeWindow = (pairId: string, state: [string, number][]) => writeCache(`win:${pairId}`, state);
export { readSkew, writeSkew } from "./store";

/** Deletes everything kept for a pairing (the Mac removed this phone). */
export function forgetPair(pairId: string): Promise<void> {
  return queued(async () => {
    const recent = (await readCache<string[]>(RECENT)) ?? [];
    for (const key of recent.filter((k) => k.startsWith(`sess:${pairId}:`))) await dropCache(key);
    await writeCache(RECENT, recent.filter((k) => !k.startsWith(`sess:${pairId}:`)));
    for (const key of [listKey(pairId), `win:${pairId}`, `skew:${pairId}`, `pushsub:${pairId}`]) await dropCache(key);
  });
}
