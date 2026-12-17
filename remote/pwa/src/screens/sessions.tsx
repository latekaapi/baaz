// The Sessions tab: every project on every paired Mac, the latest sessions
// across them, and a search that asks each Mac.
import { useSignal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import type { MacLink } from "../conn";
import { links, navigate } from "../model";
import type { Project, Row } from "../proto/wire";
import { presenceText, shortTime } from "../time";
import { SessionRow, Skeleton } from "./rows";

const RECENT = 20;
const SEARCH_WAIT_MS = 250;

export const projectPath = (link: MacLink, projectId: string) => `/p/${link.pairing.pair_id}/${encodeURIComponent(projectId)}`;

function ProjectRow({ link, project }: { link: MacLink; project: Project }) {
  const needs = (project.needs_you ?? 0) > 0;
  return (
    <li class="list-row" data-project={project.id}>
      <button class="row-button" type="button" onClick={() => navigate(projectPath(link, project.id))}>
        <span class="row-title">
          {project.folder ?? project.name}
          {needs && <span class="dot dot-needs dot-after" role="img" aria-label="Needs you" />}
        </span>
        <span class="row-meta">
          {link.pairing.mac_name}
          {project.sessions !== undefined ? ` · ${project.sessions} ${project.sessions === 1 ? "session" : "sessions"}` : ""}
          {project.updated ? ` · ${shortTime(project.updated)}` : ""}
        </span>
      </button>
    </li>
  );
}

/** One search across the Macs shown: each Mac's best matches, newest first. */
function Results({ shown, query }: { shown: MacLink[]; query: string }) {
  const found = useSignal<{ link: MacLink; row: Row }[] | null>(null);
  useEffect(() => {
    found.value = null;
    let live = true;
    const timer = setTimeout(async () => {
      const pages = await Promise.all(shown.map(async (link) => ({ link, page: await link.browse({ project_id: null, archived: false, query, after: null }) })));
      if (!live) return;
      found.value = pages.flatMap(({ link, page }) => (page?.rows ?? []).map((row) => ({ link, row }))).sort((a, b) => b.row.updated - a.row.updated);
    }, SEARCH_WAIT_MS);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [query, shown.map((l) => l.macId).join()]);
  if (found.value === null) return <Skeleton label="Results" n={3} />;
  if (found.value.length === 0) return <p class="muted">No sessions match "{query}".</p>;
  return (
    <ul class="list" aria-label="Results">
      {found.value.map(({ link, row }) => (
        <SessionRow key={`${link.macId}/${row.id}`} link={link} row={row} mac={shown.length > 1} />
      ))}
    </ul>
  );
}

export function Sessions() {
  const all = [...links.value.values()];
  const only = useSignal<string | null>(null);
  const query = useSignal("");
  const shown = all.filter((l) => only.value === null || l.macId === only.value);
  const loading = shown.some((l) => l.list.value === null);
  const recent = shown
    .flatMap((link) => (link.list.value?.rows ?? []).filter((r) => !r.archived).map((row) => ({ link, row })))
    .sort((a, b) => b.row.updated - a.row.updated)
    .slice(0, RECENT);
  const q = query.value.trim();
  return (
    <section class="screen" aria-labelledby="sessions-title">
      <div class="head-row">
        <h1 id="sessions-title" class="title">Sessions</h1>
        {all.length > 0 && <button class="btn" type="button" onClick={() => navigate("/new")}>New session</button>}
      </div>
      {all.length === 0 ? (
        <div class="empty">
          <p class="empty-lead">No Macs yet</p>
          <p class="empty-body">Pair this phone with Baaz on a Mac to browse its sessions.</p>
          <button class="btn btn-primary" type="button" onClick={() => navigate("/macs")}>Pair a Mac</button>
        </div>
      ) : (
        <>
          <label class="field">
            <span class="sr-only">Search sessions</span>
            <input class="input" type="search" placeholder="Search sessions" value={query.value} onInput={(e) => (query.value = (e.target as HTMLInputElement).value)} />
          </label>
          {all.length > 1 && (
            <div class="chips" role="group" aria-label="Macs">
              <button class="chip" type="button" aria-pressed={only.value === null} onClick={() => (only.value = null)}>All Macs</button>
              {all.map((l) => (
                <button key={l.macId} class="chip" type="button" aria-pressed={only.value === l.macId} onClick={() => (only.value = l.macId)}>
                  {l.pairing.mac_name}
                </button>
              ))}
            </div>
          )}
          {shown.filter((l) => l.presence.value.online === false).map((l) => (
            <p key={l.macId} class="row-meta" role="status">{l.pairing.mac_name}: {presenceText(l.presence.value)} · saved copy</p>
          ))}
          {q ? (
            <section class="section" aria-labelledby="results-title">
              <h2 id="results-title" class="section-title">Results</h2>
              <Results shown={shown} query={q} />
            </section>
          ) : (
            <>
              <section class="section" aria-labelledby="projects-title">
                <h2 id="projects-title" class="section-title">Projects</h2>
                {loading && shown.every((l) => !l.list.value) ? (
                  <Skeleton label="Projects" />
                ) : (
                  <ul class="list" aria-label="Projects">
                    {shown.flatMap((link) => (link.list.value?.projects ?? []).map((p) => <ProjectRow key={`${link.macId}/${p.id}`} link={link} project={p} />))}
                  </ul>
                )}
              </section>
              <section class="section" aria-labelledby="recent-title">
                <h2 id="recent-title" class="section-title">Recent</h2>
                {loading && recent.length === 0 ? (
                  <Skeleton label="Recent" />
                ) : recent.length === 0 ? (
                  <p class="muted">No sessions yet.</p>
                ) : (
                  <ul class="list" aria-label="Recent">
                    {recent.map(({ link, row }) => (
                      <SessionRow key={`${link.macId}/${row.id}`} link={link} row={row} mac={all.length > 1} />
                    ))}
                  </ul>
                )}
              </section>
            </>
          )}
        </>
      )}
    </section>
  );
}
