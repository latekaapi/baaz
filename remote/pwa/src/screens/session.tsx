// One session: its transcript, the asks waiting for an answer, and a
// composer. A sleeping Mac's session is read-only.
import { useSignal } from "@preact/signals";
import { useEffect, useMemo } from "preact/hooks";
import { markOpened } from "../cache";
import type { MacLink, Outcome } from "../conn";
import { links, navigate } from "../model";
import type { Ask, AskOption } from "../proto/wire";
import { presenceText } from "../time";
import { answerPlan, decide } from "../unlock";
import { Turn } from "./blocks";

const ANSWER: Record<string, string> = {
  once: "Allow once",
  this_session: "Allow for this session",
  always_here: "Always allow here",
  deny: "Deny",
};

const REFUSED: Record<string, string> = {
  ask_settled: "Answered on the Mac.",
  stale_command: "That was too long ago; nothing was done.",
  unknown_session: "That session is gone.",
  offline: "Your Mac is offline.",
  unlock: "Unlock wasn't confirmed; nothing was sent.",
  timeout: "Your Mac didn't answer.",
  mac_busy: "Your Mac is busy; try again.",
};

const MODES: Record<string, string> = { onRequest: "On request", acceptEdits: "Accept edits", plan: "Plan", bypassPermissions: "Full access", default: "On request" };

/** A permission mode as the Mac names it, for people. */
export function modeLabel(mode: string): string {
  if (MODES[mode]) return MODES[mode];
  const words = mode.replace(/([a-z])([A-Z])/g, "$1 $2").replaceAll("_", " ").toLowerCase();
  return words.charAt(0).toUpperCase() + words.slice(1);
}

export const refusal = (o: Outcome) => (o.ok ? "" : (REFUSED[o.code] ?? o.message));

export const optionLabel = (o: AskOption) => ANSWER[o.answer] ?? o.choice;

// An answer's refusal is kept by the session: the card shows it while it
// stands, and the session once the card has gone (it goes as soon as the
// news that it was answered elsewhere lands, and the reason must not go
// with it).
function AskCard({ link, sid, ask, readOnly, said, tell }: { link: MacLink; sid: string; ask: Ask; readOnly: boolean; said: string; tell: (said: string) => void }) {
  const busy = useSignal(false);
  const picked = useSignal<number[]>([]);
  const run = async (op: Parameters<MacLink["command"]>[0] | (() => Promise<Outcome>)) => {
    busy.value = true;
    tell(refusal(await (typeof op === "function" ? op() : link.command(op))));
    busy.value = false;
  };
  const off = readOnly || busy.value;
  const title = ask.kind === "plan" ? "Plan" : ask.headline;
  return (
    <section class="ask" aria-label={title} data-kind={ask.kind} data-ask={ask.id}>
      <p class="card-head">{title}</p>
      {ask.detail && (ask.kind === "approval" ? <pre class="mono out">{ask.detail}</pre> : <p>{ask.detail}</p>)}
      {ask.kind === "approval" && (
        <div class="actions wrap">
          {ask.options.map((o) => (
            <button
              key={o.choice}
              data-answer={o.answer}
              data-choice={o.choice}
              class={`btn ${o.answer === "once" ? "btn-primary" : ""}`}
              type="button"
              disabled={off}
              onClick={() => run(() => decide(link, { op: "decide", sid, ask_id: ask.id, choice: o.choice }, o.answer))}
            >
              {optionLabel(o)}
            </button>
          ))}
        </div>
      )}
      {ask.kind === "question" && (
        <form
          class="choices"
          onSubmit={(e) => {
            e.preventDefault();
            void run({ op: "answer", sid, ask_id: ask.id, selected: picked.value });
          }}
        >
          <fieldset class="plain-set" disabled={off}>
            <legend class="sr-only">{ask.headline}</legend>
            {ask.choices.map((c, i) => (
              <label class="choice" key={i}>
                <input
                  type={ask.multi ? "checkbox" : "radio"}
                  name={`q-${ask.id}`}
                  checked={picked.value.includes(i)}
                  onChange={(e) => {
                    const on = (e.target as HTMLInputElement).checked;
                    picked.value = ask.multi ? (on ? [...picked.value, i] : picked.value.filter((x) => x !== i)) : [i];
                  }}
                />
                <span>{c.label}</span>
              </label>
            ))}
          </fieldset>
          <button class="btn btn-primary" type="submit" disabled={off || picked.value.length === 0}>Answer</button>
        </form>
      )}
      {ask.kind === "plan" && (
        <div class="actions">
          <button class="btn" type="button" disabled={off} onClick={() => run({ op: "plan", sid, ask_id: ask.id, action: "reject" })}>Reject</button>
          <button class="btn btn-primary" type="button" disabled={off} onClick={() => run(() => answerPlan(link, { op: "plan", sid, ask_id: ask.id, action: "accept" }))}>Accept</button>
        </div>
      )}
      {ask.kind === "other" && <p class="muted">Answer this one on your Mac.</p>}
      {said && <p class="error" role="alert">{said}</p>}
    </section>
  );
}

function Composer({ link, sid, busy, readOnly }: { link: MacLink; sid: string; busy: boolean; readOnly: boolean }) {
  const text = useSignal("");
  const sending = useSignal(false);
  const said = useSignal("");
  const send = async (e: Event) => {
    e.preventDefault();
    const body = text.value.trim();
    if (!body) return;
    sending.value = true;
    const o = await link.command({ op: "send", sid, text: body });
    sending.value = false;
    said.value = refusal(o);
    if (o.ok) text.value = "";
  };
  return (
    <form class="composer" onSubmit={send}>
      <label class="sr-only" for="reply">Reply</label>
      <textarea
        id="reply"
        class="input area"
        rows={2}
        placeholder={readOnly ? "Your Mac is asleep" : "Reply"}
        disabled={readOnly}
        value={text.value}
        onInput={(e) => (text.value = (e.target as HTMLTextAreaElement).value)}
      />
      {said.value && <p class="error" role="alert">{said.value}</p>}
      <div class="actions">
        {busy && (
          <button class="btn" type="button" disabled={readOnly} onClick={async () => (said.value = refusal(await link.command({ op: "stop", sid })))}>
            Stop
          </button>
        )}
        <button class="btn btn-primary" type="submit" disabled={readOnly || sending.value || !text.value.trim()}>Send</button>
      </div>
    </form>
  );
}

export function Session({ pairId, sid }: { pairId: string; sid: string }) {
  const link = links.value.get(pairId);
  const answered = useSignal<{ ask: string; said: string } | null>(null);
  const watched = useMemo(() => {
    // Opened by the person: kept for reading while the Mac sleeps (inline approvals are not).
    if (link) void markOpened(link.pairing.pair_id, sid);
    return link?.watch(sid);
  }, [link, sid]);
  useEffect(() => () => watched?.stop(), [watched]);
  if (!link || !watched) {
    return (
      <section class="screen" aria-labelledby="session-title">
        <h1 id="session-title" class="title">Session</h1>
        <p class="muted">This Mac isn't paired with this phone.</p>
      </section>
    );
  }
  const state = watched.state.value;
  const presence = link.presence.value;
  const readOnly = presence.online === false;
  const row = link.list.value?.rows.find((r) => r.id === sid);
  const provider = link.list.value?.providers.find((p) => p.id === (state?.header.provider ?? row?.provider))?.label ?? state?.header.provider;
  return (
    <section class="screen" aria-labelledby="session-title">
      <header class="sess-head">
        <h1 id="session-title" class="title">{state?.header.title || row?.title || "Session"}</h1>
        <p class="row-meta">
          {link.pairing.mac_name}
          {provider ? <span class="badge">{provider}</span> : null}
          {state?.header.mode ? ` · ${modeLabel(state.header.mode)}` : ""}
          {state?.header.busy ? " · Working" : ""}
        </p>
        <button class="btn" type="button" onClick={() => navigate(`/s/${pairId}/${encodeURIComponent(sid)}/diff`)}>Changes</button>
      </header>
      {readOnly && (
        <p class="banner" role="status">
          {link.pairing.mac_name} is {presenceText(presence).toLowerCase()}. You can read this session; replies and answers wait until it wakes.
        </p>
      )}
      {state === null ? (
        <p class="muted">{readOnly ? "This session isn't saved on this phone." : "Loading…"}</p>
      ) : (
        <>
          <ol class="transcript" aria-label="Transcript">
            {state.turns.map((t) => (
              <Turn key={t.id} turn={t} open={new Set(state.asks.map((a) => a.id))} />
            ))}
          </ol>
          {state.asks.map((a) => (
            <AskCard
              key={a.id}
              link={link}
              sid={sid}
              ask={a}
              readOnly={readOnly}
              said={answered.value?.ask === a.id ? answered.value.said : ""}
              tell={(said) => (answered.value = said ? { ask: a.id, said } : null)}
            />
          ))}
          {answered.value && !state.asks.some((a) => a.id === answered.value?.ask) && <p class="error" role="alert">{answered.value.said}</p>}
          <Composer link={link} sid={sid} busy={state.header.busy} readOnly={readOnly} />
        </>
      )}
    </section>
  );
}
