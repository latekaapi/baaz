// A session's changes, read-only: the files with their +/− counts, and a
// file's hunks in monospace that scroll sideways.
import { useSignal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { links, navigate } from "../model";
import type { DiffHunk, MacMsg, WireFileChange } from "../proto/wire";
import { refusal } from "./session";

const LINE: Record<string, string> = { "+": "add", "-": "del", " ": "ctx" };

/** One row per path: a file edited twice is one file, its counts summed. */
export function byPath(files: WireFileChange[]): WireFileChange[] {
  const out = new Map<string, WireFileChange>();
  for (const f of files) {
    const seen = out.get(f.path);
    out.set(f.path, seen ? { ...seen, plus: seen.plus + f.plus, minus: seen.minus + f.minus } : f);
  }
  return [...out.values()];
}

function Hunks({ hunks }: { hunks: DiffHunk[] }) {
  return (
    <div class="hunks">
      {hunks.map((h, i) => (
        <pre class="mono hunk" key={i} aria-label={`Hunk ${h.header}`}>
          <span class="hunk-head">{h.header}</span>
          {h.lines.map((l, j) => (
            <span key={j} class={`dl dl-${LINE[l.k] ?? "ctx"}`}>
              {l.k === " " ? " " : l.k}
              {l.text}
            </span>
          ))}
        </pre>
      ))}
    </div>
  );
}

export function Diff({ pairId, sid }: { pairId: string; sid: string }) {
  const link = links.value.get(pairId);
  const files = useSignal<WireFileChange[] | null>(null);
  const open = useSignal<{ path: string; hunks: DiffHunk[] | null } | null>(null);
  const said = useSignal("");

  // Asked once the socket is open: opened directly, the screen renders before it is.
  const live = link?.connected.value ?? false;
  useEffect(() => {
    if (!link || !live) return;
    void link.command({ op: "diff_files", sid, turn_id: null }).then((o) => {
      if (!o.ok) said.value = refusal(o);
      else {
        said.value = "";
        files.value = byPath((o.result as Extract<MacMsg, { t: "diff_files" }>).files);
      }
    });
  }, [link, sid, live]);

  const show = async (path: string) => {
    if (!link) return;
    if (open.value?.path === path) {
      open.value = null;
      return;
    }
    open.value = { path, hunks: null };
    const o = await link.command({ op: "diff_file", sid, turn_id: null, path });
    if (!o.ok) said.value = refusal(o);
    else if (open.value?.path === path) open.value = { path, hunks: (o.result as Extract<MacMsg, { t: "diff_file" }>).hunks };
  };

  return (
    <section class="screen" aria-labelledby="diff-title">
      <header class="sess-head">
        <h1 id="diff-title" class="title">Changes</h1>
        <button class="btn" type="button" onClick={() => navigate(`/s/${pairId}/${encodeURIComponent(sid)}`)}>Back to session</button>
      </header>
      {said.value && <p class="error" role="alert">{said.value}</p>}
      {files.value === null ? (
        !said.value && <p class="muted">Loading…</p>
      ) : files.value.length === 0 ? (
        <p class="muted">No file changes in this session.</p>
      ) : (
        <ul class="list" aria-label="Changed files">
          {files.value.map((f) => (
            <li class="list-row" key={f.path}>
              <button class="row-button" type="button" aria-expanded={open.value?.path === f.path} onClick={() => show(f.path)}>
                <span class="mono file-path">{f.path}</span>
                <span class="row-meta">
                  <span class="plus">+{f.plus}</span> <span class="minus">−{f.minus}</span>
                </span>
              </button>
              {open.value?.path === f.path && (open.value.hunks === null ? <p class="muted">Loading…</p> : <Hunks hunks={open.value.hunks} />)}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
