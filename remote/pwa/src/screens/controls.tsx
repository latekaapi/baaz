// A session's settings from its header: the status line "model · effort ·
// mode" opens a sheet with what this session offers now. A setting the
// agent cannot change from here is not shown; a session that is only
// kept, or a Mac asleep, shows them disabled with the reason.
import { useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import type { MacLink } from "../conn";
import type { Choice, Op, SessHeader } from "../proto/wire";
import { modeLabel, refusal } from "./session";

const label = (choices: Choice[] | undefined, id: string | null) => (id ? (choices?.find((c) => c.id === id)?.label ?? id) : "");
/** The one mode a phone never sets. */
export const FULL_ACCESS = "allowAll";
const effortLabel = (e: string) => e.charAt(0).toUpperCase() + e.slice(1);

/** The header's status line, as words. */
export function statusLine(h: SessHeader): string {
  const c = h.controls;
  const parts = [c ? label(c.models, c.model) || h.model : h.model, c?.effort ? effortLabel(c.effort) : "", c?.mode ? label(c.modes, c.mode) : h.mode ? modeLabel(h.mode) : ""];
  if (c?.plan ?? h.plan) parts.push("Plan");
  return parts.filter(Boolean).join(" · ");
}

/** A pick shows at once, and falls back to the Mac's value if the Mac refuses it. */
function Pick({ legend, name, items, value, off, set }: { legend: string; name: string; items: Choice[]; value: string | null; off: boolean; set: (id: string) => Promise<boolean> }) {
  const chosen = useSignal<string | null>(null);
  if (chosen.value !== null && chosen.value === value) chosen.value = null;
  const shown = chosen.value ?? value;
  return (
    <fieldset class="plain-set" disabled={off}>
      <legend class="field-label">{legend}</legend>
      {items.map((it) => (
        <label class="choice" key={it.id}>
          <input
            type="radio"
            name={name}
            value={it.id}
            checked={shown === it.id}
            onChange={async () => {
              chosen.value = it.id;
              if (!(await set(it.id))) chosen.value = null;
            }}
          />
          <span>{it.label}</span>
        </label>
      ))}
    </fieldset>
  );
}

export function Controls({ link, sid, header, offline }: { link: MacLink; sid: string; header: SessHeader; offline: string | null }) {
  const open = useSignal(false);
  const busy = useSignal(false);
  const said = useSignal("");
  const sheet = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const d = sheet.current;
    if (!d) return;
    if (open.value && !d.open) d.showModal();
    if (!open.value && d.open) d.close();
  }, [open.value]);
  // Full access is never offered here, whatever a Mac lists.
  const c = header.controls && { ...header.controls, modes: header.controls.modes?.filter((m) => m.id !== FULL_ACCESS) };
  const plan = useSignal<boolean | null>(null);
  if (plan.value !== null && plan.value === c?.plan) plan.value = null;
  const reason = offline ? `${offline}. Change these when your Mac is reachable.` : !c ? "Send a message to wake this session, then change these." : "";
  const off = Boolean(reason) || busy.value;
  const run = async (op: Op) => {
    busy.value = true;
    const o = await link.command(op);
    said.value = refusal(o);
    busy.value = false;
    return o.ok;
  };
  const line = statusLine(header);
  return (
    <>
      <button class="status-line" type="button" aria-haspopup="dialog" aria-label={`Session settings: ${line || "not set"}`} onClick={() => (open.value = true)}>
        {line || "Settings"}
      </button>
      <dialog ref={sheet} class="sheet" aria-labelledby="controls-title" onClose={() => (open.value = false)}>
        <form method="dialog" class="sheet-body">
          <h2 id="controls-title" class="section-title">Session settings</h2>
          {reason && <p class="banner" role="status">{reason}</p>}
          {c?.models && c.models.length > 0 && <Pick legend="Model" name="model" items={c.models} value={c.model} off={off} set={(model) => run({ op: "set_model", sid, model })} />}
          {c?.efforts && c.efforts.length > 0 && (
            <Pick legend="Effort" name="effort" items={c.efforts.map((e) => ({ id: e, label: effortLabel(e) }))} value={c.effort} off={off} set={(effort) => run({ op: "set_effort", sid, effort })} />
          )}
          {c?.modes && c.modes.length > 0 && <Pick legend="Permissions" name="mode" items={c.modes} value={c.mode} off={off} set={(mode) => run({ op: "set_mode", sid, mode })} />}
          {c && c.plan !== null && (
            <label class="toggle">
              <input
                type="checkbox"
                role="switch"
                checked={plan.value ?? c.plan}
                disabled={off}
                onChange={async (e) => {
                  const on = (e.target as HTMLInputElement).checked;
                  plan.value = on;
                  if (!(await run({ op: "set_plan", sid, on }))) plan.value = null;
                }}
              />
              <span>Plan mode</span>
            </label>
          )}
          {c && !c.models?.length && !c.efforts?.length && !c.modes?.length && c.plan === null && <p class="muted">This agent's settings change only on the Mac.</p>}
          <p class="row-meta">Full access is only set on the Mac.</p>
          {said.value && <p class="error" role="alert">{said.value}</p>}
          <button class="btn" type="submit">Done</button>
        </form>
      </dialog>
    </>
  );
}
