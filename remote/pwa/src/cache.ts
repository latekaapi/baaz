// What the phone keeps to read while a Mac sleeps (client spec §5): each
// Mac's last list, its last 5 project pages, and the last 30 sessions
// opened (least recently opened go first), each at most 2 MB.
//
// Every value is sealed with AES-GCM under a key of its pairing's own,
// derived from K_pair (HKDF, info `baaz-cache/1`) and never extractable,
// bound to its slot by the AAD. A value that is not sealed (an older app's
// plaintext) is dropped unread. Everything goes with the pairing.
import { aesFrom, aesOpen, aesSeal, randomBytes } from "./proto/crypto";
import type { ListState, SessState } from "./streams";
import type { Pairing } from "./store";
import { cacheKeys, dropCache, readCache, writeCache } from "./store";

export const SESSIONS_KEPT = 30;
export const BROWSE_KEPT = 5;
const SESSION_MAX_BYTES = 2 * 1024 * 1024;
const INFO = "baaz-cache/1";

const utf8 = new TextEncoder();
const listKey = (pairId: string) => `list:${pairId}`;
const sessKey = (pairId: string, sid: string) => `sess:${pairId}:${sid}`;
const browseKey = (pairId: string) => `browse:${pairId}`;
const RECENT = "recent";
/** The slots whose values are content, and so sealed. */
const SEALED_SLOTS = ["list:", "sess:", "browse:"];

/** A sealed value as IndexedDB holds it. */
interface Sealed { sealed: 1; iv: Uint8Array; ct: Uint8Array }
const isSealed = (v: unknown): v is Sealed => typeof v === "object" && v !== null && (v as Sealed).sealed === 1 && (v as Sealed).iv instanceof Uint8Array && (v as Sealed).ct instanceof Uint8Array;

/** Each pairing's cache key, derived once per page, held by its K_pair. */
const keys = new WeakMap<CryptoKey, Promise<CryptoKey>>();
function keyOf(p: Pairing): Promise<CryptoKey> {
  let key = keys.get(p.base);
  if (!key) keys.set(p.base, (key = aesFrom(p.base, utf8.encode(p.pair_id), utf8.encode(INFO))));
  return key;
}

async function put(p: Pairing, slot: string, value: unknown): Promise<void> {
  const iv = randomBytes(12);
  const ct = await aesSeal(await keyOf(p), iv, utf8.encode(slot), utf8.encode(JSON.stringify(value)));
  await writeCache(slot, { sealed: 1, iv, ct } satisfies Sealed);
}

async function take<T>(p: Pairing, slot: string): Promise<T | undefined> {
  const v = await readCache<unknown>(slot);
  if (v === undefined) return undefined;
  if (!isSealed(v)) {
    await dropCache(slot);
    return undefined;
  }
  const plain = await aesOpen(await keyOf(p), v.iv, utf8.encode(slot), v.ct);
  return plain ? (JSON.parse(new TextDecoder().decode(plain)) as T) : undefined;
}

export const cachedList = (p: Pairing) => take<ListState>(p, listKey(p.pair_id));
export const cachedSession = (p: Pairing, sid: string) => take<SessState>(p, sessKey(p.pair_id, sid));
/** Through the one queue, as every write is: a wipe never races it. */
export const keepList = (p: Pairing, list: ListState) => queued(() => put(p, listKey(p.pair_id), list));

/** One saved project page: what was asked (as JSON) and the page. */
interface SavedPage<T> { ask: string; page: T }

/** A first page the Mac sent, kept for its Mac's last 5 asks. */
export function keepBrowse<T>(p: Pairing, ask: unknown, page: T): Promise<void> {
  return queued(async () => {
    const slot = browseKey(p.pair_id);
    const key = JSON.stringify(ask);
    const pages = ((await take<SavedPage<T>[]>(p, slot)) ?? []).filter((s) => s.ask !== key);
    pages.unshift({ ask: key, page });
    await put(p, slot, pages.slice(0, BROWSE_KEPT));
  });
}

export async function cachedBrowse<T>(p: Pairing, ask: unknown): Promise<T | undefined> {
  const key = JSON.stringify(ask);
  return ((await take<SavedPage<T>[]>(p, browseKey(p.pair_id))) ?? []).find((s) => s.ask === key)?.page;
}

/** Session writes, one after another: each reads and rewrites the recent list. */
let chain: Promise<unknown> = Promise.resolve();
const queued = <T>(work: () => Promise<T>): Promise<T> => {
  const next = chain.then(work, work);
  chain = next.catch(() => undefined);
  return next;
};

/** The person opened this session: it becomes the most recent; the 31st most recent is dropped. */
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
export function keepSession(p: Pairing, sid: string, state: SessState): Promise<void> {
  return queued(async () => {
    if (JSON.stringify(state).length > SESSION_MAX_BYTES) return;
    const key = sessKey(p.pair_id, sid);
    if (!((await readCache<string[]>(RECENT)) ?? []).includes(key)) return;
    await put(p, key, state);
  });
}

/** Drops every content value an older app kept in the clear. Run once at start. */
export async function dropPlaintext(): Promise<number> {
  let dropped = 0;
  for (const slot of await cacheKeys()) {
    if (!SEALED_SLOTS.some((s) => slot.startsWith(s))) continue;
    if (!isSealed(await readCache<unknown>(slot))) {
      await dropCache(slot);
      dropped++;
    }
  }
  return dropped;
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

/** Deletes everything kept for a pairing (the Mac removed this phone); its key goes with its pairing record. */
export function forgetPair(pairId: string): Promise<void> {
  return queued(async () => {
    const recent = (await readCache<string[]>(RECENT)) ?? [];
    await writeCache(RECENT, recent.filter((k) => !k.startsWith(`sess:${pairId}:`)));
    for (const slot of await cacheKeys()) {
      if (slot.endsWith(`:${pairId}`) || slot.startsWith(`sess:${pairId}:`)) await dropCache(slot);
    }
  });
}
