// The app's state, as signals the screens read.
import { signal } from "@preact/signals";
import { parseLink, type PairLink } from "./proto/link";
import { listPairings, type Pairing } from "./store";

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
addEventListener("popstate", () => (route.value = location.pathname));

export function navigate(path: string, replace = false): void {
  if (replace) history.replaceState(null, "", path);
  else history.pushState(null, "", path);
  route.value = path;
}

/** The paired Macs; null until IndexedDB has answered. */
export const pairings = signal<Pairing[] | null>(null);

export async function loadPairings(): Promise<void> {
  pairings.value = (await listPairings()).sort((a, b) => a.paired_at - b.paired_at);
}
