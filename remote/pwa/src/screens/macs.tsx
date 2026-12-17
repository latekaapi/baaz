// The Macs this phone is paired with, and how to pair another.
import { useSignal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { ownBuild, shortHash } from "../buildhash";
import { readNotifyApprove, writeNotifyApprove } from "../store";
import { setUnlockRequired, unlockRequired } from "../unlock";
import { evicted, links, openPairLink, pairings, removedFrom } from "../model";
import { presenceText } from "../time";

function AddMac() {
  const text = useSignal("");
  const bad = useSignal(false);
  const go = (e: Event) => {
    e.preventDefault();
    if (!openPairLink(text.value)) bad.value = true;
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

/** Asks to show notifications (a tap is needed), then gives each Mac the subscription. */
function Notifications() {
  const state = useSignal(typeof Notification === "undefined" ? "unsupported" : Notification.permission);
  if (state.value !== "default") return null;
  const ask = async () => {
    state.value = await Notification.requestPermission();
    if (state.value === "granted") for (const link of links.value.values()) void link.offerPush();
  };
  return (
    <div class="card">
      <p>Get a notification when a session needs you.</p>
      <button class="btn" type="button" onClick={() => void ask()}>Turn on notifications</button>
    </div>
  );
}

/** The app's version and build hash: which build this phone runs (a label, not a tamper check). */
function ThisApp() {
  const build = useSignal<string | null | undefined>(undefined);
  const unlock = useSignal<boolean | null>(null);
  // The value being set while the screen lock answers: the switch shows it
  // and takes no second tap, and no redraw in between puts the box back.
  const setting = useSignal<boolean | null>(null);
  const failed = useSignal(false);
  const notify = useSignal<boolean | null>(null);
  const notifySetting = useSignal<boolean | null>(null);
  useEffect(() => {
    void ownBuild().then((h) => (build.value = h));
    void unlockRequired().then((on) => (unlock.value = on));
    void readNotifyApprove().then((on) => (notify.value = on));
  }, []);
  const toggleNotify = async (on: boolean) => {
    notifySetting.value = on;
    await writeNotifyApprove(on);
    notify.value = on;
    notifySetting.value = null;
  };
  const toggle = async (box: HTMLInputElement) => {
    const on = box.checked;
    failed.value = false;
    setting.value = on;
    if (await setUnlockRequired(on)) unlock.value = on;
    else failed.value = true;
    setting.value = null;
  };
  return (
    <section class="card" aria-labelledby="app-title">
      <h2 id="app-title" class="card-title">This app</h2>
      <label class="toggle">
        <input
          type="checkbox"
          role="switch"
          checked={setting.value ?? unlock.value === true}
          disabled={unlock.value === null || setting.value !== null}
          onChange={(e) => void toggle(e.target as HTMLInputElement)}
        />
        <span>Require unlock to approve</span>
      </label>
      <p class="muted">Approving asks for this phone's screen lock, and notifications offer no Approve.</p>
      {failed.value && <p class="error" role="alert">This phone couldn't set up its screen lock for Baaz.</p>}
      <label class="toggle">
        <input
          type="checkbox"
          role="switch"
          checked={notifySetting.value ?? notify.value === true}
          disabled={notify.value === null || notifySetting.value !== null || unlock.value === true}
          onChange={(e) => void toggleNotify((e.target as HTMLInputElement).checked)}
        />
        <span>Approve from notifications</span>
      </label>
      <p class="muted">
        {unlock.value === true
          ? "Off while approving needs the screen lock."
          : "Approve and Deny on a notification work from the lock screen, without unlocking. Off: notifications only open the app."}
      </p>
      <p class="muted">Version {__BAAZ_VERSION__}</p>
      <p class="muted">
        Build <span class="mono" data-build={build.value ?? ""}>{build.value === undefined ? "…" : build.value === null ? "unknown" : shortHash(build.value)}</span>
      </p>
    </section>
  );
}

export function Macs() {
  const list = pairings.value;
  return (
    <section class="screen" aria-labelledby="macs-title">
      <h1 id="macs-title" class="title">Macs</h1>
      {evicted.value && (
        <p class="banner" role="alert">This phone forgot its pairings — pair again.</p>
      )}
      {removedFrom.value.map((name) => (
        <p class="banner" role="alert" key={name}>This phone was removed from {name}.</p>
      ))}
      {list && list.length > 0 && <Notifications />}
      {list === null ? null : list.length === 0 ? (
        <div class="empty">
          <p class="empty-lead">No Macs yet</p>
          <p class="empty-body">Pair this phone with Baaz on a Mac to see its sessions here.</p>
        </div>
      ) : (
        <ul class="list" aria-label="Paired Macs">
          {list.map((p) => {
            const link = links.value.get(p.pair_id);
            const presence = link?.presence.value ?? { online: null, lastSeen: null };
            const waiting = link?.list.value?.rows.filter((r) => r.state === "needs_you" && !r.archived).length ?? 0;
            return (
              <li class="list-row" key={p.pair_id} data-mac={p.mac_id}>
                <span class="row-title">{p.mac_name}</span>
                <span class="row-meta">
                  <span class={`dot ${presence.online ? "dot-on" : "dot-off"}`} aria-hidden="true" />
                  <span class="presence">{presenceText(presence)}</span>
                  {waiting > 0 ? ` · ${waiting} waiting` : ""}
                </span>
              </li>
            );
          })}
        </ul>
      )}
      <AddMac />
      <ThisApp />
    </section>
  );
}
