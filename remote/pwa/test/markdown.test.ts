// The transcript's markdown, parsed to a plain tree the screen draws as
// elements: never HTML, so nothing an agent writes becomes markup.
import { describe, expect, it } from "vitest";
import { parseMarkdown, parseInline } from "../src/markdown";

describe("markdown", () => {
  it("splits paragraphs on blank lines and keeps single line breaks", () => {
    expect(parseMarkdown("One\ntwo\n\nThree")).toEqual([
      { k: "p", inline: [{ k: "text", text: "One\ntwo" }] },
      { k: "p", inline: [{ k: "text", text: "Three" }] },
    ]);
  });

  it("reads headings, quotes and fenced code (kept verbatim)", () => {
    expect(parseMarkdown("## Plan\n> careful\n\n```rust\nfn main() { **not bold** }\n```")).toEqual([
      { k: "h", level: 2, inline: [{ k: "text", text: "Plan" }] },
      { k: "quote", inline: [{ k: "text", text: "careful" }] },
      { k: "code", lang: "rust", text: "fn main() { **not bold** }" },
    ]);
  });

  it("reads bullet and numbered lists", () => {
    expect(parseMarkdown("- one\n* two\n\n1. first\n2. second")).toEqual([
      { k: "ul", items: [[{ k: "text", text: "one" }], [{ k: "text", text: "two" }]] },
      { k: "ol", start: 1, items: [[{ k: "text", text: "first" }], [{ k: "text", text: "second" }]] },
    ]);
  });

  it("an unclosed fence runs to the end", () => {
    expect(parseMarkdown("```\nstill code")).toEqual([{ k: "code", lang: "", text: "still code" }]);
  });

  it("reads inline code, bold, italics and links (a link keeps its address in view)", () => {
    expect(parseInline("Run `cargo test` **now**, *please*: [docs](https://example.com/a)")).toEqual([
      { k: "text", text: "Run " },
      { k: "code", text: "cargo test" },
      { k: "text", text: " " },
      { k: "strong", text: "now" },
      { k: "text", text: ", " },
      { k: "em", text: "please" },
      { k: "text", text: ": " },
      { k: "link", text: "docs", href: "https://example.com/a" },
    ]);
  });

  it("markup in the text stays text", () => {
    const tree = parseMarkdown('<script>alert(1)</script> <img src=x onerror="y">');
    expect(tree).toEqual([{ k: "p", inline: [{ k: "text", text: '<script>alert(1)</script> <img src=x onerror="y">' }] }]);
  });

  it("stars inside words and lone stars stay as written", () => {
    expect(parseInline("a*b*c and 2 * 3")).toEqual([{ k: "text", text: "a*b*c and 2 * 3" }]);
  });
});
