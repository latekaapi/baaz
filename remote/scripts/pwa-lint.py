#!/usr/bin/env python3
"""The phone app takes every colour and size from tokens.css (spec §4.1).

Fails on a hex colour, rgb()/hsl() colour or px length anywhere in
remote/pwa/src except the generated tokens.css: in CSS anywhere, in
TypeScript inside string or template literals. `--self-test` checks that
planted literals are caught.
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent / "pwa" / "src"
HEX = re.compile(r"#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})\b")
PX = re.compile(r"(?:(?<![\w-])\d*\.?\d+|\})px\b")
FUNC = re.compile(r"\b(?:rgba?|hsla?)\s*\(")
STRING = re.compile(r"\"(?:[^\"\\\n]|\\.)*\"|'(?:[^'\\\n]|\\.)*'|`(?:[^`\\]|\\.)*`", re.S)
COMMENT_CSS = re.compile(r"/\*.*?\*/", re.S)


def problems(name: str, text: str) -> list[str]:
    out = []
    if name.endswith(".css"):
        text = COMMENT_CSS.sub(lambda m: "\n" * m.group(0).count("\n"), text)
        spans = [(0, text)]
    else:
        spans = [(m.start(), m.group(0)) for m in STRING.finditer(text)]
    for start, chunk in spans:
        for rx, what in ((HEX, "hex colour"), (PX, "px length"), (FUNC, "colour function")):
            for m in rx.finditer(chunk):
                line = text.count("\n", 0, start + m.start()) + 1
                out.append(f"{name}:{line}: {what} {m.group(0)!r}: use a token from tokens.css")
    return out


def self_test() -> None:
    planted = {
        "a.css": ".x { color: #12abef; }",
        "b.css": ".x { padding: 12px; }",
        "c.tsx": 'const s = { color: "#fff" };',
        "d.ts": "el.style.width = `${n}px`;",
        "e.css": ".x { background: rgba(0,0,0,.2); }",
    }
    clean = {
        "f.css": "/* 12px is fine in a comment */ .x { padding: var(--sp-4); color: var(--ink); }",
        "g.tsx": 'const link = "#v1.abc"; const n = 12; // 12px in a comment',
        "h.ts": "const id = 'px-1';",
    }
    for name, text in planted.items():
        assert problems(name, text), f"missed {name}"
    for name, text in clean.items():
        assert not problems(name, text), f"false alarm {name}: {problems(name, text)}"
    print("pwa-lint self-test ok")


def main() -> int:
    if "--self-test" in sys.argv:
        self_test()
        return 0
    found, files = [], 0
    for f in sorted(ROOT.rglob("*")):
        if f.suffix not in (".css", ".ts", ".tsx") or f.name == "tokens.css":
            continue
        files += 1
        found += problems(str(f.relative_to(ROOT.parent.parent)), f.read_text())
    for p in found:
        print(p)
    print(f"pwa-lint: {files} files, {len(found)} problems")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
