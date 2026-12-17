// A transcript's blocks, as the phone shows them: text as written, tools
// folded to one line (open for the output), cards for asks and plans.
import type { WireBlock, WireTool, WireTurn } from "../proto/wire";

const TOOL_STATE: Record<string, string> = { pending: "Waiting", running: "Running", success: "Done", error: "Failed", cancelled: "Cancelled" };
const CARD_STATE: Record<string, string> = { pending: "Waiting for you", allowed: "Allowed", denied: "Denied", cancelled: "Cancelled" };

function Tool({ tool }: { tool: WireTool }) {
  return (
    <details class="tool" data-state={tool.status}>
      <summary class="tool-line">
        <span class="tool-verb">{tool.verb}</span> <span class="tool-title">{tool.title}</span>
        <span class={`tool-state tool-${tool.status}`}>{TOOL_STATE[tool.status]}</span>
      </summary>
      {tool.output_tail && <pre class="mono out">{tool.output_tail}</pre>}
    </details>
  );
}

export function Block({ block }: { block: WireBlock }) {
  switch (block.kind) {
    case "text":
      return <p class="b-text">{block.text}</p>;
    case "thinking":
      return (
        <details class="b-thinking">
          <summary>Thinking</summary>
          <p class="muted">{block.text}</p>
        </details>
      );
    case "tool":
      return <Tool tool={block} />;
    case "tool_group":
      return (
        <details class="tool">
          <summary class="tool-line">{block.summary}</summary>
          {block.tools.map((t, i) => (
            <Tool key={i} tool={t} />
          ))}
        </details>
      );
    case "approval":
      return (
        <div class="b-card" data-kind="approval">
          <p class="card-head">{block.headline}</p>
          {block.detail && <pre class="mono out">{block.detail}</pre>}
          <p class={`card-state card-${block.state}`}>{CARD_STATE[block.state]}</p>
        </div>
      );
    case "question":
      return (
        <div class="b-card" data-kind="question">
          <p class="card-head">{block.prompt}</p>
          <ul class="plain">{block.choices.map((c, i) => <li key={i}>{c}</li>)}</ul>
          <p class="card-state">{block.answered ? "Answered" : "Waiting for you"}</p>
        </div>
      );
    case "plan":
      return (
        <div class="b-card" data-kind="plan">
          <p class="card-head">Plan</p>
          <ol class="plain">{block.items.map((it, i) => <li key={i}>{it}</li>)}</ol>
          <p class="card-state">{block.state}</p>
        </div>
      );
    case "todo":
      return (
        <ul class="b-todo" aria-label="To-do">
          {block.items.map((it, i) => (
            <li key={i} data-state={it.state}>
              <span class="todo-mark" aria-hidden="true">{it.state === "completed" ? "✓" : it.state === "in_progress" ? "▸" : "○"}</span> {it.label}
            </li>
          ))}
        </ul>
      );
    case "error":
      return (
        <div class="b-error" role="note">
          <p class="card-head">{block.title}</p>
          {block.detail && <p class="muted">{block.detail}</p>}
        </div>
      );
    case "marker":
      return <p class="b-marker">{block.text || "Stopped"}</p>;
    case "file_changes":
      return (
        <ul class="b-files" aria-label="Changed files">
          {block.files.map((f) => (
            <li key={f.path}>
              <span class="mono">{f.path}</span> <span class="plus">+{f.plus}</span> <span class="minus">−{f.minus}</span>
            </li>
          ))}
        </ul>
      );
    case "goal":
      return (
        <div class="b-card" data-kind="goal">
          <p class="card-head">Goal</p>
          <p>{block.objective}</p>
          <p class="card-state">{block.status}</p>
        </div>
      );
    default:
      return <p class="b-marker">{block.title}</p>;
  }
}

/** Asks still open are answered from their own cards, so the transcript skips them. */
const shown = (b: WireBlock, open: Set<string>) => !("id" in b && (b.kind === "approval" || b.kind === "question" || b.kind === "plan") && open.has(b.id));

export function Turn({ turn, open = new Set() }: { turn: WireTurn; open?: Set<string> }) {
  if (turn.role === "user") {
    return (
      <li class="turn turn-user" aria-label="You">
        {turn.blocks.map((b, i) => (
          <Block key={i} block={b} />
        ))}
      </li>
    );
  }
  return (
    <li class="turn turn-assistant" aria-label="Agent">
      {turn.blocks.map((b, i) => (shown(b, open) ? <Block key={i} block={b} /> : null))}
      {turn.truncated && <p class="b-marker">Earlier output is on the Mac.</p>}
      {turn.failed && <p class="error">This turn failed.</p>}
    </li>
  );
}
