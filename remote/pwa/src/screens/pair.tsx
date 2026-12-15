// Pairing with a Mac from its link: confirm, compare four emoji, done.
import { useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import { deviceName, pair, PairError, type PairFailure } from "../pair";
import type { PairLink } from "../proto/link";
import type { SasEmoji } from "../proto/sas";
import { loadPairings, navigate, pairLink } from "../model";
import { markPaired } from "../cache";
import { savePairing } from "../store";

type Step =
  | { at: "confirm" }
  | { at: "connecting" }
  | { at: "compare"; emoji: SasEmoji[] }
  | { at: "waiting" }
  | { at: "done"; name: string }
  | { at: "failed"; why: PairFailure };

const FAILED: Record<PairFailure, string> = {
  expired: "This pairing code has expired. On your Mac, choose Pair a phone again.",
  unreachable: "Couldn't reach the relay. Check this phone's connection and try again.",
  bad_signature: "This code isn't from the Mac it names. Nothing was saved.",
  mismatch: "Pairing stopped because the emoji didn't match. Nothing was saved.",
  declined: "The Mac stopped pairing. Nothing was saved.",
  bad_confirm: "The Mac's confirmation didn't check out. Nothing was saved.",
  closed: "The connection closed before pairing finished. Nothing was saved.",
};

export function Pair() {
  const opened = pairLink.value;
  // A new link starts over.
  return <PairFlow key={opened?.at ?? 0} link={opened?.link ?? null} />;
}

function PairFlow({ link }: { link: PairLink | null }) {
  const step = useSignal<Step>({ at: "confirm" });
  const answer = useRef<((yes: boolean) => void) | null>(null);
  useEffect(() => () => answer.current?.(false), []);

  if (!link) {
    return (
      <section class="screen" aria-labelledby="pair-title">
        <h1 id="pair-title" class="title">Pair a Mac</h1>
        <p class="error" role="alert">This isn't a Baaz pairing link.</p>
        <button class="btn" type="button" onClick={() => navigate("/macs", true)}>Back to Macs</button>
      </section>
    );
  }

  const start = async () => {
    step.value = { at: "connecting" };
    try {
      const pairing = await pair(link, deviceName(), {
        compare: (emoji) =>
          new Promise<boolean>((resolve) => {
            answer.current = resolve;
            step.value = { at: "compare", emoji };
          }),
        waiting: () => (step.value = { at: "waiting" }),
      });
      await savePairing(pairing);
      markPaired();
      // Ask the browser not to clear what this phone keeps.
      void navigator.storage?.persist?.();
      await loadPairings();
      step.value = { at: "done", name: pairing.mac_name };
    } catch (e) {
      step.value = { at: "failed", why: e instanceof PairError ? e.why : "closed" };
    }
  };
  const say = (yes: boolean) => {
    answer.current?.(yes);
    answer.current = null;
  };

  const s = step.value;
  return (
    <section class="screen" aria-labelledby="pair-title" aria-live="polite">
      <h1 id="pair-title" class="title">Pair a Mac</h1>
      {s.at === "confirm" && (
        <>
          <p>Pair this phone with the Mac that showed this code? You'll compare four emoji next.</p>
          <button class="btn btn-primary" type="button" onClick={start}>Pair</button>
        </>
      )}
      {s.at === "connecting" && <p class="muted">Connecting to your Mac…</p>}
      {s.at === "compare" && (
        <>
          <p>Do these match the emoji on your Mac?</p>
          <ol class="sas" aria-label="Pairing emoji">
            {s.emoji.map((e, i) => (
              <li class="sas-item" key={i}>
                <span class="sas-emoji" aria-hidden="true">{e.emoji}</span>
                <span class="sas-name">{e.name}</span>
              </li>
            ))}
          </ol>
          <div class="actions">
            <button class="btn" type="button" onClick={() => say(false)}>They don't match</button>
            <button class="btn btn-primary" type="button" onClick={() => say(true)}>They match</button>
          </div>
        </>
      )}
      {s.at === "waiting" && <p class="muted">Waiting for your Mac to confirm…</p>}
      {s.at === "done" && (
        <>
          <p role="status">Paired with {s.name}.</p>
          <button class="btn btn-primary" type="button" onClick={() => navigate("/", true)}>Open inbox</button>
        </>
      )}
      {s.at === "failed" && (
        <>
          <p class="error" role="alert">{FAILED[s.why]}</p>
          <button class="btn" type="button" onClick={() => navigate("/macs", true)}>Back to Macs</button>
        </>
      )}
    </section>
  );
}
