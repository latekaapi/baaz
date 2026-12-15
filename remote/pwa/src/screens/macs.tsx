// The Macs this phone is paired with, and how to pair another.
import { useSignal } from "@preact/signals";
import { parseLink } from "../proto/link";
import { navigate, pairings } from "../model";

function AddMac() {
  const text = useSignal("");
  const bad = useSignal(false);
  const go = (e: Event) => {
    e.preventDefault();
    const link = parseLink(text.value.trim());
    if (!link) {
      bad.value = true;
      return;
    }
    navigate(`/pair${text.value.trim().slice(text.value.trim().indexOf("#"))}`);
  };
  return (
    <form class="card" onSubmit={go} aria-labelledby="add-title">
      <h2 id="add-title" class="card-title">Pair a Mac</h2>
      <p class="muted">On your Mac, open Baaz › Settings › Devices › Pair a phone, then scan the code with this phone's camera, or paste its link here.</p>
      <label class="field">
        <span class="field-label">Pairing link</span>
        <input
          class="input"
          type="url"
          inputMode="url"
          autoComplete="off"
          value={text.value}
          aria-invalid={bad.value}
          onInput={(e) => {
            text.value = (e.target as HTMLInputElement).value;
            bad.value = false;
          }}
        />
      </label>
      {bad.value && <p class="error" role="alert">That is not a Baaz pairing link.</p>}
      <button class="btn btn-primary" type="submit">Continue</button>
    </form>
  );
}

export function Macs() {
  const list = pairings.value;
  return (
    <section class="screen" aria-labelledby="macs-title">
      <h1 id="macs-title" class="title">Macs</h1>
      {list === null ? null : list.length === 0 ? (
        <div class="empty">
          <p class="empty-lead">No Macs yet</p>
          <p class="empty-body">Pair this phone with Baaz on a Mac to see its sessions here.</p>
        </div>
      ) : (
        <ul class="list" aria-label="Paired Macs">
          {list.map((p) => (
            <li class="list-row" key={p.pair_id}>
              <span class="row-title">{p.mac_name}</span>
              <span class="row-meta">Paired {new Date(p.paired_at).toLocaleDateString()}</span>
            </li>
          ))}
        </ul>
      )}
      <AddMac />
    </section>
  );
}
