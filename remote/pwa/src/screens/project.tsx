// One project on one Mac: its sessions newest first, a page at a time as
// the person scrolls, archived ones behind a switch, and New session here.
import { useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import type { BrowseResult } from "../conn";
import { links, navigate } from "../model";
import type { Cursor, Row } from "../proto/wire";
import { offlineLine } from "../time";
import { SessionRow, Skeleton } from "./rows";

export function ProjectScreen({ pairId, projectId }: { pairId: string; projectId: string }) {
  const link = links.value.get(pairId);
  const archived = useSignal(false);
  const rows = useSignal<Row[] | null>(null);
  const next = useSignal<Cursor | null>(null);
  const total = useSignal<number | null>(null);
  const busy = useSignal(false);
  const failed = useSignal(false);
  const savedPage = useSignal(false);
  const end = useRef<HTMLDivElement>(null);
  // Each load knows which list it was for: a switch flip drops a late page.
  const generation = useRef(0);

  const load = async (fresh: boolean) => {
    if (!link || (busy.value && !fresh)) return;
    const mine = fresh ? ++generation.current : generation.current;
    busy.value = true;
    failed.value = false;
    const page: BrowseResult | null = await link.browse({ project_id: projectId, archived: archived.value, query: null, after: fresh ? null : next.value });
    if (mine !== generation.current) return;
    busy.value = false;
    if (!page) {
      failed.value = true;
      if (fresh) rows.value = rows.value ?? [];
      return;
    }
    const held = fresh ? [] : (rows.value ?? []);
    const ids = new Set(held.map((r) => r.id));
    savedPage.value = page.saved === true;
    rows.value = [...held, ...page.rows.filter((r) => !ids.has(r.id))];
    next.value = page.next;
    total.value = page.total;
  };

  useEffect(() => {
    rows.value = null;
    next.value = null;
    void load(true);
  }, [link, projectId, archived.value]);

  // The next page as the end of the list comes into view.
  useEffect(() => {
    const el = end.current;
    if (!el) return;
    const seen = new IntersectionObserver((entries) => {
      if (entries.some((e) => e.isIntersecting) && next.value && !busy.value) void load(false);
    });
    seen.observe(el);
    return () => seen.disconnect();
  }, [end.current, next.value]);

  if (!link) {
    return (
      <section class="screen" aria-labelledby="project-title">
        <h1 id="project-title" class="title">Project</h1>
        <p class="muted">This Mac isn't paired with this phone.</p>
      </section>
    );
  }
  const project = link.list.value?.projects.find((p) => p.id === projectId);
  const offline = offlineLine(link);
  const asleep = offline !== null;
  const saved = (link.list.value?.rows ?? []).filter((r) => r.project_id === projectId && r.archived === archived.value).sort((a, b) => b.updated - a.updated);
  // Asleep: the list the phone saved stands in for the pages.
  const shown = rows.value && rows.value.length > 0 ? rows.value : asleep && failed.value ? saved : rows.value;
  return (
    <section class="screen" aria-labelledby="project-title">
      <div class="head-row">
        <h1 id="project-title" class="title">{project?.folder ?? project?.name ?? "Project"}</h1>
        <button
          class="btn"
          type="button"
          disabled={asleep}
          onClick={() => navigate(`/new?mac=${encodeURIComponent(pairId)}&project=${encodeURIComponent(projectId)}`)}
        >
          New session here
        </button>
      </div>
      <p class="row-meta">
        {link.pairing.mac_name}
        {total.value !== null ? ` · ${total.value} ${archived.value ? "archived" : total.value === 1 ? "session" : "sessions"}` : ""}
      </p>
      <label class="toggle">
        <input type="checkbox" role="switch" checked={archived.value} onChange={(e) => (archived.value = (e.target as HTMLInputElement).checked)} />
        <span>Archived</span>
      </label>
      {offline && (failed.value || savedPage.value) && <p class="banner" role="status">{link.pairing.mac_name}: {offline}</p>}
      {shown === null ? (
        <Skeleton label="Sessions" />
      ) : shown.length === 0 ? (
        <p class="muted">{failed.value ? "Your Mac didn't answer." : archived.value ? "No archived sessions." : "No sessions in this project yet."}</p>
      ) : (
        <ul class="list" aria-label="Sessions">
          {shown.map((row) => (
            <SessionRow key={row.id} link={link} row={row} done={() => void load(true)} />
          ))}
        </ul>
      )}
      <div ref={end} class="list-end">
        {next.value && (
          <button class="btn" type="button" disabled={busy.value} onClick={() => load(false)}>
            {busy.value ? "Loading…" : "Load more"}
          </button>
        )}
      </div>
    </section>
  );
}
