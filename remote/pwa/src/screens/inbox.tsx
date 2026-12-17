// The home screen: every Mac's sessions that want attention, in three
// sections, each row naming its Mac.
import { useSignal } from "@preact/signals";
import { useEffect, useMemo } from "preact/hooks";
import { evicted, inbox, links, navigate, type InboxRow } from "../model";
import { presenceText, shortTime } from "../time";
import { decide as send } from "../unlock";
import { refusal } from "./session";

/** Approve (once) or Deny, inline, for a session waiting on an approval. */
function InlineApproval({ row, link }: InboxRow) {
  const watched = useMemo(() => link.watch(row.id), [link, row.id]);
  useEffect(() => () => watched.stop(), [watched]);
  const busy = useSignal(false);
  const said = useSignal("");
  const ask = watched.state.value?.asks.find((a) => a.kind === "approval");
  if (!ask) return null;
  const once = ask.options.find((o) => o.answer === "once");
  const deny = ask.options.find((o) => o.answer === "deny");
  const asleep = link.presence.value.online === false;
  const decide = async (choice: string, answer: string) => {
    busy.value = true;
    said.value = refusal(await send(link, { op: "decide", sid: row.id, ask_id: ask.id, choice }, answer));
    busy.value = false;
  };
  return (
    <div class="inline-ask">
      {ask.detail && <pre class="mono out">{ask.detail}</pre>}
      <div class="actions">
        {deny && (
          <button class="btn" type="button" disabled={busy.value || asleep} aria-label={`Deny: ${row.title}`} onClick={() => decide(deny.choice, "deny")}>
            Deny
          </button>
        )}
        {once && (
          <button class="btn btn-primary" type="button" disabled={busy.value || asleep} aria-label={`Approve once: ${row.title}`} onClick={() => decide(once.choice, "once")}>
            Approve
          </button>
        )}
      </div>
      {said.value && <p class="error" role="alert">{said.value}</p>}
    </div>
  );
}

const NEED: Record<string, string> = { approval: "Approval", question: "Question", plan: "Plan", other: "Needs you" };

function Item({ row, link }: InboxRow) {
  const asleep = link.presence.value.online === false;
  const label = row.state === "needs_you" ? NEED[row.need ?? "other"] : row.state === "working" ? "Working" : row.state === "failed" ? "Failed" : "Finished";
  return (
    <li class="list-row" data-mac={link.macId}>
      <button
        class="row-button"
        type="button"
        onClick={() => navigate(`/s/${link.pairing.pair_id}/${encodeURIComponent(row.id)}`)}
      >
        <span class="row-title">{row.title}</span>
        <span class="row-meta">
          <span class={`state state-${row.state}`}>{label}</span> · {link.pairing.mac_name}
          {asleep ? ` · ${presenceText(link.presence.value)}` : ""} · {shortTime(row.updated)}
        </span>
      </button>
      {row.state === "needs_you" && row.need === "approval" && <InlineApproval row={row} link={link} />}
    </li>
  );
}

function Section({ title, rows }: { title: string; rows: InboxRow[] }) {
  if (rows.length === 0) return null;
  const id = `inbox-${title.toLowerCase().replace(/\s+/g, "-")}`;
  return (
    <section class="section" aria-labelledby={id}>
      <h2 id={id} class="section-title">{title}</h2>
      <ul class="list" aria-label={title}>
        {rows.map((r) => (
          <Item key={`${r.link.macId}/${r.row.id}`} {...r} />
        ))}
      </ul>
    </section>
  );
}

export function Inbox() {
  const rows = inbox.value;
  const none = links.value.size === 0;
  return (
    <section class="screen" aria-labelledby="inbox-title">
      <div class="head-row">
        <h1 id="inbox-title" class="title">Inbox</h1>
        {!none && <button class="btn" type="button" onClick={() => navigate("/new")}>New session</button>}
      </div>
      {none ? (
        <div class="empty">
          <p class="empty-lead">{evicted.value ? "This phone forgot its pairings — pair again." : "No Macs yet"}</p>
          <p class="empty-body">Pair this phone with Baaz on a Mac to see its sessions here.</p>
          <button class="btn btn-primary" type="button" onClick={() => navigate("/macs")}>Pair a Mac</button>
        </div>
      ) : rows.length === 0 ? (
        <div class="empty">
          <p class="empty-lead">Nothing waiting</p>
          <p class="empty-body">Sessions that need you, are working or just finished show up here.</p>
        </div>
      ) : (
        <>
          <Section title="Needs you" rows={rows.filter((r) => r.row.state === "needs_you")} />
          <Section title="Working" rows={rows.filter((r) => r.row.state === "working")} />
          <Section title="Finished" rows={rows.filter((r) => r.row.state === "done_unread" || r.row.state === "failed")} />
        </>
      )}
    </section>
  );
}
