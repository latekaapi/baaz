// A session as a row, the same on every list: title, the agent that runs it,
// its state, branch and last activity, and an unread dot.
import type { MacLink } from "../conn";
import { navigate } from "../model";
import type { Row } from "../proto/wire";
import { shortTime } from "../time";
import { ManageMenu } from "./manage";

const STATE: Record<string, string> = {
  needs_you: "Needs you",
  working: "Working",
  failed: "Failed",
  done_unread: "Finished",
  idle: "Idle",
};

export const sessionPath = (link: MacLink, sid: string) => `/s/${link.pairing.pair_id}/${encodeURIComponent(sid)}`;

/** The agent's name as the Mac names it, else its id. */
export const providerLabel = (link: MacLink, id: string) => link.list.value?.providers.find((p) => p.id === id)?.label ?? id;

export function SessionRow({ link, row, mac, done }: { link: MacLink; row: Row; mac?: boolean; done?: () => void }) {
  return (
    <li class="list-row list-row-menu" data-sid={row.id} data-mac={link.macId}>
      <button class="row-button" type="button" onClick={() => navigate(sessionPath(link, row.id) + (row.archived ? "?archived" : ""))}>
        <span class="row-title">
          {row.title}
          {row.unread && <span class="dot dot-on dot-after" aria-label="Unread" role="img" />}
        </span>
        <span class="row-meta">
          <span class="badge">{providerLabel(link, row.provider)}</span> <span class={`state state-${row.state}`}>{row.archived ? "Archived" : (STATE[row.state] ?? row.state)}</span>
          {row.branch ? ` · ${row.branch}` : ""}
          {mac ? ` · ${link.pairing.mac_name}` : ""} · {shortTime(row.updated)}
        </span>
      </button>
      <ManageMenu link={link} session={{ id: row.id, title: row.title, project_id: row.project_id, archived: row.archived }} done={done} />
    </li>
  );
}

/** Rows standing in while a list loads: never "No sessions" before the Mac has said. */
export function Skeleton({ label, n = 4 }: { label: string; n?: number }) {
  return (
    <ul class="list" aria-label={label} aria-busy="true">
      {Array.from({ length: n }, (_, i) => (
        <li key={i} class="list-row skeleton" aria-hidden="true">
          <span class="skel skel-title" />
          <span class="skel skel-meta" />
        </li>
      ))}
    </ul>
  );
}
