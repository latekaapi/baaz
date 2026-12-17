// A session's ⋯ menu, on its row and in its header: Rename, Move to
// project and Archive (both with Undo), or Unarchive. Each is the Mac's own
// verb; what the Mac refuses shows in its words.
import { signal, useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import type { MacLink } from "../conn";
import type { Op } from "../proto/wire";
import { refusal } from "./session";

/** What a session's menu acts on. */
export interface Managed { id: string; title: string; project_id: string | null; archived: boolean }

/** The one toast the app shows: what just happened, and Undo when it can be undone. */
export const toast = signal<{ text: string; undo?: () => Promise<void>; at: number } | null>(null);
const TOAST_MS = 6000;

export function say(text: string, undo?: () => Promise<void>): void {
  const at = performance.now();
  toast.value = { text, undo, at };
  setTimeout(() => {
    if (toast.value?.at === at) toast.value = null;
  }, TOAST_MS);
}

export function Toast() {
  const t = toast.value;
  if (!t) return null;
  return (
    <div class="toast" role="status" aria-label="Notice">
      <span>{t.text}</span>
      {t.undo && (
        <button
          class="btn"
          type="button"
          onClick={async () => {
            const undo = t.undo!;
            toast.value = null;
            await undo();
          }}
        >
          Undo
        </button>
      )}
    </div>
  );
}

type View = "menu" | "rename" | "move";

export function ManageMenu({ link, session, done }: { link: MacLink; session: Managed; done?: () => void }) {
  const open = useSignal(false);
  const view = useSignal<View>("menu");
  const busy = useSignal(false);
  const said = useSignal("");
  const name = useSignal(session.title);
  const target = useSignal("");
  const sheet = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const d = sheet.current;
    if (!d) return;
    if (open.value && !d.open) d.showModal();
    if (!open.value && d.open) d.close();
  }, [open.value]);
  const asleep = link.presence.value.online === false;
  const projects = (link.list.value?.projects ?? []).filter((p) => p.id !== session.project_id);
  const projectName = (id: string | null) => link.list.value?.projects.find((p) => p.id === id)?.name ?? "its project";

  const run = async (op: Op, words: string, undo?: Op): Promise<void> => {
    busy.value = true;
    const o = await link.command(op);
    busy.value = false;
    if (!o.ok) {
      said.value = refusal(o);
      return;
    }
    open.value = false;
    done?.();
    say(
      words,
      undo &&
        (async () => {
          const back = await link.command(undo);
          say(back.ok ? "Undone" : refusal(back));
          done?.();
        }),
    );
  };

  const show = (v: View) => {
    said.value = "";
    view.value = v;
    name.value = session.title;
    target.value = "";
  };
  return (
    <>
      <button
        class="btn btn-icon"
        type="button"
        aria-haspopup="dialog"
        aria-label={`More actions: ${session.title}`}
        disabled={asleep}
        onClick={() => {
          show("menu");
          open.value = true;
        }}
      >
        ⋯
      </button>
      <dialog ref={sheet} class="sheet" aria-label={`Actions for ${session.title}`} onClose={() => (open.value = false)}>
        <div class="sheet-body">
          <p class="section-title">{session.title}</p>
          {view.value === "menu" && (
            <div class="actions wrap">
              {!session.archived && <button class="btn" type="button" onClick={() => show("rename")}>Rename</button>}
              {!session.archived && projects.length > 0 && <button class="btn" type="button" onClick={() => show("move")}>Move to project</button>}
              {session.archived ? (
                <button class="btn" type="button" disabled={busy.value} onClick={() => run({ op: "unarchive", sid: session.id }, "Brought back")}>Unarchive</button>
              ) : (
                <button class="btn" type="button" disabled={busy.value} onClick={() => run({ op: "archive", sid: session.id }, "Archived", { op: "unarchive", sid: session.id })}>Archive</button>
              )}
            </div>
          )}
          {view.value === "rename" && (
            <form
              class="choices"
              onSubmit={(e) => {
                e.preventDefault();
                void run({ op: "rename", sid: session.id, name: name.value.trim() }, "Renamed");
              }}
            >
              <label class="field">
                <span class="field-label">Name</span>
                <input class="input" maxLength={120} value={name.value} onInput={(e) => (name.value = (e.target as HTMLInputElement).value)} />
              </label>
              <button class="btn btn-primary" type="submit" disabled={busy.value || !name.value.trim() || name.value.trim() === session.title}>Save</button>
            </form>
          )}
          {view.value === "move" && (
            <form
              class="choices"
              onSubmit={(e) => {
                e.preventDefault();
                const to = target.value;
                const undo = session.project_id ? ({ op: "move", sid: session.id, project_id: session.project_id } as Op) : undefined;
                void run({ op: "move", sid: session.id, project_id: to }, `Moved to ${projectName(to)}`, undo);
              }}
            >
              <fieldset class="plain-set">
                <legend class="field-label">Move to</legend>
                {projects.map((p) => (
                  <label class="choice" key={p.id}>
                    <input type="radio" name="move-to" value={p.id} checked={target.value === p.id} onChange={() => (target.value = p.id)} />
                    <span>{p.name}</span>
                  </label>
                ))}
              </fieldset>
              <p class="row-meta">Only where it is listed changes; its folder stays.</p>
              <button class="btn btn-primary" type="submit" disabled={busy.value || !target.value}>Move</button>
            </form>
          )}
          {said.value && <p class="error" role="alert">{said.value}</p>}
          <button class="btn" type="button" onClick={() => (open.value = false)}>Cancel</button>
        </div>
      </dialog>
    </>
  );
}
