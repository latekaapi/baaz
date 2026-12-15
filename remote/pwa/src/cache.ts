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

/** Keeps a session and marks it most recent; the 11th most recent is dropped. */
export async function keepSession(pairId: string, sid: string, state: SessState): Promise<void> {
  if (JSON.stringify(state).length > SESSION_MAX_BYTES) return;
  const key = sessKey(pairId, sid);
  await writeCache(key, state);
  const recent = ((await readCache<string[]>(RECENT)) ?? []).filter((k) => k !== key);
  recent.unshift(key);
  for (const old of recent.splice(SESSIONS_KEPT)) await dropCache(old);
  await writeCache(RECENT, recent);
}

/** Set once a pairing is saved: if pairings later vanish, storage was evicted. */
const PAIRED_FLAG = "baaz.paired";
export const markPaired = () => localStorage.setItem(PAIRED_FLAG, "1");
export const wasPaired = () => localStorage.getItem(PAIRED_FLAG) === "1";
export const forgetPaired = () => localStorage.removeItem(PAIRED_FLAG);
