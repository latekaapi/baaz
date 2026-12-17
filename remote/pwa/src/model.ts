// The app's state, as signals the screens read.
import { computed, signal } from "@preact/signals";
import { MacLink } from "./conn";
import type { Row } from "./proto/wire";
import { parseLink, type PairLink } from "./proto/link";
import { dropPlaintext, forgetPair, forgetPaired, wasPaired } from "./cache";
import { listPairings, removePairing, type Pairing } from "./store";

/** The path the app shows. */
export const route = signal(location.pathname);

/** The pairing link last opened, or null for a bad one. */
export const pairLink = signal<{ link: PairLink | null; at: number } | null>(null);

/**
 * A pairing link in the address bar is read once and removed from it: its
 * fragment holds the slot token. A second link in the same page arrives as
 * a hash change.
 */
function takeLink(): void {
  if (location.pathname !== "/pair" || !location.hash) return;
  pairLink.value = { link: parseLink(location.href), at: performance.now() };
  history.replaceState(null, "", "/pair");
  route.value = "/pair";
}

takeLink();
addEventListener("hashchange", takeLink);

/** Opens a pasted pairing link; false when it is not one. The token never enters history. */
export function openPairLink(text: string): boolean {
  const link = parseLink(text.trim());
  if (!link) return false;
  pairLink.value = { link, at: performance.now() };
  navigate("/pair");
  return true;
}
addEventListener("popstate", () => (route.value = location.pathname));

export function navigate(path: string, replace = false): void {
  if (replace) history.replaceState(null, "", path);
  else history.pushState(null, "", path);
  // The route is the path; a screen reads its query from the address bar.
  route.value = location.pathname;
}

/** The paired Macs; null until IndexedDB has answered. */
export const pairings = signal<Pairing[] | null>(null);

/** One live link per paired Mac, by pair id. */
export const links = signal<Map<string, MacLink>>(new Map());

/** True when this phone had pairings and the browser has since cleared them. */
export const evicted = signal(false);

/** Macs that removed this phone since the app opened, by name. */
export const removedFrom = signal<string[]>([]);

/** The Mac removed this phone: its key and everything kept for it are deleted. */
async function forget(p: Pairing): Promise<void> {
  await removePairing(p.pair_id).catch(() => undefined);
  await forgetPair(p.pair_id).catch(() => undefined);
  removedFrom.value = [...removedFrom.value, p.mac_name];
  // Removed on purpose, not evicted by the browser.
  if ((await listPairings()).length === 0) forgetPaired();
  await loadPairings();
}

/** An older app kept sessions in the clear: gone before anything reads them. */
let swept: Promise<unknown> | null = null;

export async function loadPairings(): Promise<void> {
  await (swept ??= dropPlaintext().catch(() => 0));
  const list = (await listPairings()).sort((a, b) => a.paired_at - b.paired_at);
  evicted.value = list.length === 0 && wasPaired();
  pairings.value = list;
  const next = new Map<string, MacLink>();
  for (const p of list) {
    const live = links.value.get(p.pair_id);
    if (live) next.set(p.pair_id, live);
    else {
      const link = new MacLink(p);
      link.removed.subscribe((gone) => {
        if (gone) void forget(p);
      });
      void link.begin();
      next.set(p.pair_id, link);
    }
  }
  for (const [id, link] of links.value) if (!next.has(id)) link.stop();
  links.value = next;
}

export interface InboxRow {
  row: Row;
  link: MacLink;
}

const ORDER: Record<string, number> = { needs_you: 0, working: 1, failed: 2, done_unread: 2 };

/** Every Mac's rows that want attention, newest first within each section. */
export const inbox = computed(() => {
  const out: InboxRow[] = [];
  for (const link of links.value.values()) {
    for (const row of link.list.value?.rows ?? []) {
      if (row.state in ORDER && !row.archived) out.push({ row, link });
    }
  }
  return out.sort((a, b) => ORDER[a.row.state]! - ORDER[b.row.state]! || b.row.updated - a.row.updated);
});
