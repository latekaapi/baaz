#!/usr/bin/env python3
"""Validate local Markdown links and Rust type links in the architecture guide."""

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GUIDE = ROOT / "docs" / "architecture.md"
LINK = re.compile(r"\[([^\]]+)\]\(([^\s)]+)\)")
TYPE_LABEL = re.compile(r"`([A-Z][A-Za-z0-9_]*)`")
DECLARATION = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?"
    r"(?:struct|enum|trait|type|union)\s+([A-Za-z_][A-Za-z0-9_]*)\b",
    re.MULTILINE,
)


def main():
    paths = set()
    types = set()
    errors = []
    for number, line in enumerate(GUIDE.read_text(encoding="utf-8").splitlines(), 1):
        for label, target in LINK.findall(line):
            if "://" in target or target.startswith("#"):
                continue
            path = (GUIDE.parent / target.split("#", 1)[0]).resolve()
            if not path.is_relative_to(ROOT) or not path.exists():
                errors.append(f"line {number}: missing repository path {target}")
                continue
            paths.add(path)
            match = TYPE_LABEL.fullmatch(label)
            if match:
                name = match[1]
                if path.suffix != ".rs" or name not in DECLARATION.findall(path.read_text(encoding="utf-8")):
                    errors.append(f"line {number}: no Rust type {name} declared in {target}")
                    continue
                types.add((path, name))
    for error in errors:
        print(f"{GUIDE.name}:{error}")
    if errors:
        return 1
    print(f"architecture: {len(paths)} repository paths and {len(types)} Rust types verified")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
