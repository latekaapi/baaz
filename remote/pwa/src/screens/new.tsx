// Starting a session from the phone: Mac → project → provider (only the
// ones the Mac has enabled, named as the Mac names them) → prompt.
import { useSignal } from "@preact/signals";
import { useMemo } from "preact/hooks";
import { links, navigate, pairings } from "../model";
import { FULL_ACCESS } from "./controls";
import { refusal } from "./session";

function Choice({ name, legend, items, value, set }: {
  name: string;
  legend: string;
  items: { id: string; label: string; note?: string; off?: boolean }[];
  value: string;
  set: (id: string) => void;
}) {
  return (
    <fieldset class="plain-set">
      <legend class="field-label">{legend}</legend>
      {items.map((it) => (
        <label class="choice" key={it.id}>
          <input type="radio" name={name} value={it.id} checked={value === it.id} disabled={it.off} onChange={() => set(it.id)} />
          <span>
            {it.label}
            {it.note && <span class="row-meta"> · {it.note}</span>}
          </span>
        </label>
      ))}
    </fieldset>
  );
}

/** `/new?mac=<pair id>&project=<id>`: the sheet opens filled in. */
function deepLink(): { mac: string; project: string } {
  const q = new URLSearchParams(location.search);
  return { mac: q.get("mac") ?? "", project: q.get("project") ?? "" };
}

export function NewSession() {
  const all = [...links.value.values()];
  const asked = useMemo(deepLink, []);
  const picked = useSignal("");
  // One Mac needs no choosing, even when the pairings load after this screen.
  // A deep link's Mac, once the pairings have loaded; one Mac needs no choosing.
  const linked = all.some((l) => l.pairing.pair_id === asked.mac) ? asked.mac : "";
  const macId = { value: picked.value || linked || (all.length === 1 ? all[0]!.pairing.pair_id : "") };
  const project = useSignal(asked.project);
  const provider = useSignal("");
  const model = useSignal("");
  const effort = useSignal("");
  const mode = useSignal("");
  const prompt = useSignal("");
  const busy = useSignal(false);
  const said = useSignal("");
  const link = links.value.get(macId.value);
  const list = link?.list.value;
  const providers = (list?.providers ?? []).filter((p) => p.enabled);
  if (provider.value && !providers.some((p) => p.id === provider.value)) provider.value = "";
  if (!provider.value && providers.length === 1) provider.value = providers[0]!.id;
  const agent = providers.find((p) => p.id === provider.value);
  // The Mac's own default for each, unless the person picks; never Full access.
  const models = agent?.models ?? [];
  const efforts = agent?.efforts ?? [];
  const modes = (agent?.modes ?? []).filter((m) => m.id !== FULL_ACCESS);
  if (model.value && !models.some((m) => m.id === model.value)) model.value = "";
  if (effort.value && !efforts.includes(effort.value)) effort.value = "";
  if (mode.value && !modes.some((m) => m.id === mode.value)) mode.value = "";
  if (project.value && list && !list.projects.some((p) => p.id === project.value)) project.value = "";
  const asleep = link?.presence.value.online === false;

  const start = async (e: Event) => {
    e.preventDefault();
    if (!link) return;
    busy.value = true;
    const o = await link.command({
      op: "new_session",
      project_id: project.value,
      provider: provider.value,
      model: model.value || null,
      prompt: prompt.value.trim(),
      ...(effort.value ? { effort: effort.value } : {}),
      ...(mode.value ? { mode: mode.value } : {}),
    });
    busy.value = false;
    if (!o.ok) {
      said.value = refusal(o);
      return;
    }
    const sid = (o.result as { sid?: unknown } | null)?.sid;
    if (typeof sid === "string") navigate(`/s/${link.pairing.pair_id}/${encodeURIComponent(sid)}`, true);
  };

  if (pairings.value === null) return null;
  if (all.length === 0) {
    return (
      <section class="screen" aria-labelledby="new-title">
        <h1 id="new-title" class="title">New session</h1>
        <p class="muted">Pair a Mac first.</p>
      </section>
    );
  }
  const ready = link && !asleep && project.value && provider.value && prompt.value.trim() && !busy.value;
  return (
    <form class="screen" aria-labelledby="new-title" onSubmit={start}>
      <h1 id="new-title" class="title">New session</h1>
      {all.length > 1 && (
        <Choice
          name="mac"
          legend="Mac"
          items={all.map((l) => ({ id: l.pairing.pair_id, label: l.pairing.mac_name, note: l.presence.value.online === false ? "asleep" : undefined }))}
          value={macId.value}
          set={(id) => {
            picked.value = id;
            project.value = "";
          }}
        />
      )}
      {link && asleep && <p class="banner" role="status">{link.pairing.mac_name} is asleep; start the session when it wakes.</p>}
      {link && list && (
        <>
          <Choice name="project" legend="Project" items={list.projects.map((p) => ({ id: p.id, label: p.name }))} value={project.value} set={(id) => (project.value = id)} />
          <Choice name="provider" legend="Agent" items={providers.map((p) => ({ id: p.id, label: p.label }))} value={provider.value} set={(id) => (provider.value = id)} />
          {models.length > 0 && <Choice name="model" legend="Model" items={[{ id: "", label: "Default" }, ...models]} value={model.value} set={(id) => (model.value = id)} />}
          {efforts.length > 0 && (
            <Choice
              name="effort"
              legend="Effort"
              items={[{ id: "", label: "Default" }, ...efforts.map((e) => ({ id: e, label: e.charAt(0).toUpperCase() + e.slice(1) }))]}
              value={effort.value}
              set={(id) => (effort.value = id)}
            />
          )}
          {modes.length > 0 && (
            <Choice name="mode" legend="Permissions" items={[{ id: "", label: "Project default" }, ...modes]} value={mode.value} set={(id) => (mode.value = id)} />
          )}
          <p class="row-meta">Full access is only set on the Mac.</p>
          <label class="field">
            <span class="field-label">What should it do?</span>
            <textarea class="input area" rows={4} value={prompt.value} onInput={(e) => (prompt.value = (e.target as HTMLTextAreaElement).value)} />
          </label>
        </>
      )}
      {link && !list && <p class="muted">Loading {link.pairing.mac_name}'s projects…</p>}
      {said.value && <p class="error" role="alert">{said.value}</p>}
      <button class="btn btn-primary" type="submit" disabled={!ready}>Start</button>
    </form>
  );
}
