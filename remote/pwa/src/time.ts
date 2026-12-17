// Short times for the phone: "14:02" today, "Mon 14:02" this week, else a date.
export function shortTime(ms: number, now = Date.now()): string {
  const d = new Date(ms);
  const hm = d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const today = new Date(now);
  if (d.toDateString() === today.toDateString()) return hm;
  if (now - ms < 6 * 86_400_000) return `${d.toLocaleDateString([], { weekday: "short" })} ${hm}`;
  return d.toLocaleDateString();
}

import type { MacLink, Presence } from "./conn";

/**
 * Why a Mac's sessions are a saved copy, or null when it is reachable:
 * "Can't reach the relay" (this phone's side) or "Asleep · saved copy from
 * 14:02" (the Mac's).
 */
export function offlineLine(link: MacLink): string | null {
  if (link.relayDown.value) return "Can't reach the relay · saved copy";
  const p = link.presence.value;
  if (p.online !== false) return null;
  return p.lastSeen ? `Asleep · saved copy from ${shortTime(p.lastSeen)}` : "Asleep · saved copy";
}

/** How a Mac's presence reads: "Online", "Asleep since 14:02", "Offline", "Connecting…". */
export function presenceText(p: Presence): string {
  if (p.online === null) return "Connecting…";
  if (p.online) return "Online";
  return p.lastSeen ? `Asleep since ${shortTime(p.lastSeen)}` : "Offline";
}
