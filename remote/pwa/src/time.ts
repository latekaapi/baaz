// Short times for the phone: "14:02" today, "Mon 14:02" this week, else a date.
export function shortTime(ms: number, now = Date.now()): string {
  const d = new Date(ms);
  const hm = d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const today = new Date(now);
  if (d.toDateString() === today.toDateString()) return hm;
  if (now - ms < 6 * 86_400_000) return `${d.toLocaleDateString([], { weekday: "short" })} ${hm}`;
  return d.toLocaleDateString();
}

import type { Presence } from "./conn";

/** How a Mac's presence reads: "Online", "Asleep since 14:02", "Offline", "Connecting…". */
export function presenceText(p: Presence): string {
  if (p.online === null) return "Connecting…";
  if (p.online) return "Online";
  return p.lastSeen ? `Asleep since ${shortTime(p.lastSeen)}` : "Offline";
}
