// A small markdown reader for transcript text. It makes a plain tree that
// the screen draws as elements (never HTML), so nothing an agent writes
// becomes markup. It reads what agents write most: paragraphs, headings,
// quotes, fenced code, lists, inline code, bold, italics and links.

export type Inline =
  | { k: "text"; text: string }
  | { k: "code"; text: string }
  | { k: "strong"; text: string }
  | { k: "em"; text: string }
  | { k: "link"; text: string; href: string };

export type Block =
  | { k: "p"; inline: Inline[] }
  | { k: "h"; level: number; inline: Inline[] }
  | { k: "quote"; inline: Inline[] }
  | { k: "code"; lang: string; text: string }
  | { k: "ul"; items: Inline[][] }
  | { k: "ol"; start: number; items: Inline[][] };

const FENCE = /^\s*```\s*([\w+-]*)\s*$/;
const HEADING = /^(#{1,6})\s+(.*)$/;
const BULLET = /^\s*[-*+]\s+(.*)$/;
const NUMBERED = /^\s*(\d{1,9})[.)]\s+(.*)$/;
const QUOTE = /^\s*>\s?(.*)$/;

export function parseMarkdown(source: string): Block[] {
  const lines = source.replace(/\r\n?/g, "\n").split("\n");
  const out: Block[] = [];
  let para: string[] = [];
  const flush = () => {
    if (para.length) out.push({ k: "p", inline: parseInline(para.join("\n")) });
    para = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    const fence = FENCE.exec(line);
    if (fence) {
      flush();
      const body: string[] = [];
      while (++i < lines.length && !FENCE.test(lines[i]!)) body.push(lines[i]!);
      out.push({ k: "code", lang: fence[1] ?? "", text: body.join("\n") });
      continue;
    }
    if (!line.trim()) {
      flush();
      continue;
    }
    const heading = HEADING.exec(line);
    if (heading) {
      flush();
      out.push({ k: "h", level: heading[1]!.length, inline: parseInline(heading[2]!) });
      continue;
    }
    const list = BULLET.exec(line) ? "ul" : NUMBERED.exec(line) ? "ol" : null;
    if (list) {
      flush();
      const items: Inline[][] = [];
      const start = list === "ol" ? Number(NUMBERED.exec(line)![1]) : 1;
      for (; i < lines.length; i++) {
        const m = list === "ul" ? BULLET.exec(lines[i]!) : NUMBERED.exec(lines[i]!);
        if (!m) break;
        items.push(parseInline(list === "ul" ? m[1]! : m[2]!));
      }
      i--;
      out.push(list === "ul" ? { k: "ul", items } : { k: "ol", start, items });
      continue;
    }
    const quote = QUOTE.exec(line);
    if (quote) {
      flush();
      const body: string[] = [];
      for (; i < lines.length && QUOTE.test(lines[i]!); i++) body.push(QUOTE.exec(lines[i]!)![1]!);
      i--;
      out.push({ k: "quote", inline: parseInline(body.join("\n")) });
      continue;
    }
    para.push(line);
  }
  flush();
  return out;
}

// Code first (nothing inside it is read), then links, bold, italics. Stars
// or underscores must hug their words, so `2 * 3` and `a*b*c` stay text.
const INLINE = /`([^`\n]+)`|\[([^\]\n]+)\]\(([^)\s]+)\)|\*\*(?=\S)([^*\n]+?)(?<=\S)\*\*|(?<![\w*])\*(?=\S)([^*\n]+?)(?<=\S)\*(?![\w*])|(?<![\w_])_(?=\S)([^_\n]+?)(?<=\S)_(?![\w_])/g;

export function parseInline(text: string): Inline[] {
  const out: Inline[] = [];
  let at = 0;
  const push = (piece: Inline) => {
    const last = out[out.length - 1];
    if (piece.k === "text" && last?.k === "text") last.text += piece.text;
    else out.push(piece);
  };
  for (const m of text.matchAll(INLINE)) {
    if (m.index! > at) push({ k: "text", text: text.slice(at, m.index) });
    if (m[1] !== undefined) push({ k: "code", text: m[1] });
    else if (m[2] !== undefined) push({ k: "link", text: m[2], href: m[3]! });
    else if (m[4] !== undefined) push({ k: "strong", text: m[4] });
    else push({ k: "em", text: (m[5] ?? m[6])! });
    at = m.index! + m[0].length;
  }
  if (at < text.length) push({ k: "text", text: text.slice(at) });
  return out;
}
