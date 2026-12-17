// What the phone keeps, in IndexedDB. K_pair is held only as a
// non-extractable HKDF key: the page can use it but never read it back.
export interface Pairing {
  pair_id: string;
  mac_id: string;
  mac_name: string;
  /** The relay, ws:// or wss://. */
  relay: string;
  /** The bearer the relay knows this phone by (a routing token, not a key). */
  token: string;
  /** K_pair, non-extractable. */
  base: CryptoKey;
  paired_at: number;
}

const DB = "baaz";
const PAIRS = "pairs";
const CACHE = "cache";

let opened: Promise<IDBDatabase> | null = null;

function db(): Promise<IDBDatabase> {
  opened ??= new Promise((resolve, reject) => {
    const req = indexedDB.open(DB, 1);
    req.onupgradeneeded = () => {
      req.result.createObjectStore(PAIRS, { keyPath: "pair_id" });
      req.result.createObjectStore(CACHE);
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
  return opened;
}

function run<T>(store: string, mode: IDBTransactionMode, act: (s: IDBObjectStore) => IDBRequest<T>): Promise<T> {
  return db().then(
    (d) =>
      new Promise<T>((resolve, reject) => {
        const req = act(d.transaction(store, mode).objectStore(store));
        req.onsuccess = () => resolve(req.result);
        req.onerror = () => reject(req.error);
      }),
  );
}

export const listPairings = () => run<Pairing[]>(PAIRS, "readonly", (s) => s.getAll() as IDBRequest<Pairing[]>);
export const savePairing = (p: Pairing) => run(PAIRS, "readwrite", (s) => s.put(p)).then(() => undefined);
export const removePairing = (pairId: string) => run(PAIRS, "readwrite", (s) => s.delete(pairId));
export const readCache = <T>(key: string) => run<T | undefined>(CACHE, "readonly", (s) => s.get(key) as IDBRequest<T | undefined>);
export const writeCache = (key: string, value: unknown) => run(CACHE, "readwrite", (s) => s.put(value, key)).then(() => undefined);
export const cacheKeys = () => run<IDBValidKey[]>(CACHE, "readonly", (s) => s.getAllKeys()).then((ks) => ks.filter((k): k is string => typeof k === "string"));
export const dropCache = (key: string) => run(CACHE, "readwrite", (s) => s.delete(key)).then(() => undefined);
/** The Mac's clock minus the phone's, ms: the page and the worker offset by it. */
/** The credential id approvals need the screen lock for ("Require unlock to approve"); absent when off. */
export const readUnlock = () => readCache<string>("unlock");
export const writeUnlock = (credentialId: string) => writeCache("unlock", credentialId);
export const dropUnlock = () => dropCache("unlock");
/** "Approve from notifications": off (absent) until the person turns it on. */
export const readNotifyApprove = async () => (await readCache<boolean>("notify-approve")) === true;
export const writeNotifyApprove = (on: boolean) => (on ? writeCache("notify-approve", true) : dropCache("notify-approve"));

export const readSkew = (pairId: string) => readCache<number>(`skew:${pairId}`);
export const writeSkew = (pairId: string, skew: number) => writeCache(`skew:${pairId}`, skew);
