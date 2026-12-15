// The home screen: every Mac's sessions that want attention, in three
// sections, each row naming its Mac.
import { inbox, links, navigate, type InboxRow } from "../model";
import { presenceText, shortTime } from "../time";

const NEED: Record<string, string> = { approval: "Approval", question: "Question", plan: "Plan", other: "Needs you" };

function Item({ row, link }: InboxRow) {
  const asleep = link.presence.value.online === false;
  const label = row.state === "needs_you" ? NEED[row.need ?? "other"] : row.state === "working" ? "Working" : row.state === "failed" ? "Failed" : "Finished";
  return (
    <li class="list-row" data-mac={link.macId}>
      <button
        class="row-button"
        type="button"
        aria-label={`${row.title}, ${link.pairing.mac_name}, ${label}`}
        onClick={() => navigate(`/s/${link.pairing.pair_id}/${encodeURIComponent(row.id)}`)}
      >
        <span class="row-title">{row.title}</span>
        <span class="row-meta">
          <span class={`state state-${row.state}`}>{label}</span> · {link.pairing.mac_name}
          {asleep ? ` · ${presenceText(link.presence.value)}` : ""} · {shortTime(row.updated)}
        </span>
      </button>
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
      <h1 id="inbox-title" class="title">Inbox</h1>
      {none ? (
        <div class="empty">
          <p class="empty-lead">No Macs yet</p>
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
