// A transcript's blocks, as the phone shows them: text read as markdown
// (drawn as elements, never HTML), tools folded to one line (open for the
// output), cards for asks and plans.
import { parseMarkdown, type Inline } from "../markdown";
import type { WireBlock, WireTool, WireTurn } from "../proto/wire";

const TOOL_STATE: Record<string, string> = { pending: "Waiting", running: "Running", success: "Done", error: "Failed", cancelled: "Cancelled" };
const CARD_STATE: Record<string, string> = { pending: "Waiting for you", allowed: "Allowed", denied: "Denied", cancelled: "Cancelled" };

const TODO: Record<string, { mark: string; words: string }> = {
  done: { mark: "✓", words: "Done" },
  running: { mark: "▸", words: "In progress" },
  pending: { mark: "○", words: "To do" },
};

function Spans({ inline }: { inline: Inline[] }) {
  return (
    <>
      {inline.map((piece, i) => {
        switch (piece.k) {
          case "code":
            return <code key={i} class="md-code">{piece.text}</code>;
          case "strong":
            return <strong key={i}>{piece.text}</strong>;
          case "em":
            return <em key={i}>{piece.text}</em>;
          // A link keeps its address in view and is not followed from here.
          case "link":
            return <span key={i} class="md-link">{piece.text} <span class="muted">({piece.href})</span></span>;
          default:
            return piece.text;
        }
      })}
    </>
  );
}

/** Transcript text, read as markdown. */
export function Markdown({ text }: { text: string }) {
  return (
    <div class="b-text">
      {parseMarkdown(text).map((block, i) => {
        switch (block.k) {
          case "h":
            return <p key={i} class={`md-h md-h${Math.min(block.level, 3)}`} role="heading" aria-level={Math.min(block.level + 2, 6)}><Spans inline={block.inline} /></p>;
          case "quote":
            return <blockquote key={i} class="md-quote"><Spans inline={block.inline} /></blockquote>;
          case "code":
            return <pre key={i} class="mono out md-pre" aria-label={block.lang ? `${block.lang} code` : "Code"}><code>{block.text}</code></pre>;
          case "ul":
            return <ul key={i} class="md-list">{block.items.map((item, j) => <li key={j}><Spans inline={item} /></li>)}</ul>;
          case "ol":
            return <ol key={i} class="md-list" start={block.start}>{block.items.map((item, j) => <li key={j}><Spans inline={item} /></li>)}</ol>;
          default:
            return <p key={i} class="md-p"><Spans inline={block.inline} /></p>;
        }
      })}
    </div>
  );
}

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
      return <Markdown text={block.text} />;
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
              <span class="todo-mark" aria-hidden="true">{(TODO[it.state] ?? TODO.pending!).mark}</span>
              <span class="sr-only">{(TODO[it.state] ?? TODO.pending!).words}: </span> {it.label}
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
