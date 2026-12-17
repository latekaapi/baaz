#!/usr/bin/env python3
"""The relay logs ids, sizes and close codes only (spec §3, §0.2).

Fails on any console call in remote/relay/src that is not marked
`// log: ids-only`, and on a marked one that names a frame, message, body,
text, token, key, secret or signature. `--self-test` checks the rule
catches planted lines.
"""
import pathlib
import re
import sys

CALL = re.compile(r"\bconsole\s*\.\s*\w+\s*\(")
MARK = "// log: ids-only"
CONTENT = re.compile(r"\b(text|message|msg|frame|body|plain\w*|payload|token|key|secret|enroll|sig|m)\b", re.I)


def problems(path: str, source: str) -> list[str]:
    out = []
    for n, line in enumerate(source.splitlines(), 1):
        if not CALL.search(line):
            continue
        code = line.split(MARK)[0]
        if MARK not in line:
            out.append(f"{path}:{n}: console call without '{MARK}'")
        elif CONTENT.search(CALL.split(code, 1)[1]):
            out.append(f"{path}:{n}: log names content: {line.strip()}")
    return out


def self_test() -> None:
    bad = [
        "console.log(text);",
        "console.log(JSON.stringify(msg)); // log: ids-only",
        "console.error('frame', frame.length, body) // log: ids-only",
    ]
    good = ["console.log('closed', pairId, code); // log: ids-only", "const consoleish = 1;"]
    for line in bad:
        assert problems("t", line), f"missed: {line}"
    for line in good:
        assert not problems("t", line), f"false alarm: {line}"
    print("relay-lint self-test ok")


def main() -> int:
    if "--self-test" in sys.argv:
        self_test()
        return 0
    root = pathlib.Path(__file__).resolve().parent.parent / "relay" / "src"
    found = []
    files = sorted(root.rglob("*.ts"))
    for f in files:
        found += problems(str(f.relative_to(root.parent.parent)), f.read_text())
    for p in found:
        print(p)
    print(f"relay-lint: {len(files)} files, {len(found)} problems")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
