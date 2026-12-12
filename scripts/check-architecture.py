#!/usr/bin/env python3
"""Validate local Markdown links and Rust type links in the architecture guide,
and hold the architecture ratchets (docs/95 6.1, `arch_ratchets.py`).

    python3 scripts/check-architecture.py               # links + ratchets
    python3 scripts/check-architecture.py --tighten     # record fallen counts (its own commit)
    python3 scripts/check-architecture.py --self-test   # plant one defect per ratchet in a copy, expect failure
"""

import argparse, json, os, shutil, sys, tempfile
import re
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import arch_ratchets

ROOT = Path(__file__).resolve().parent.parent
AUI = Path(os.environ.get("AUI_SOURCE_DIR", ROOT.parent / "agentic-ui"))
RATCHETS = ROOT / "fixtures" / "architecture-ratchets.json"
GUIDE = ROOT / "docs" / "architecture.md"
LINK = re.compile(r"\[([^\]]+)\]\(([^\s)]+)\)")
TYPE_LABEL = re.compile(r"`([A-Z][A-Za-z0-9_]*)`")
DECLARATION = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?"
    r"(?:struct|enum|trait|type|union)\s+([A-Za-z_][A-Za-z0-9_]*)\b",
    re.MULTILINE,
)


def links():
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


def ratchets(tighten):
    counts = arch_ratchets.measure(ROOT, AUI)
    limits = json.loads(RATCHETS.read_text()) if RATCHETS.exists() else {}
    if tighten:
        RATCHETS.write_text(json.dumps(arch_ratchets.tightened(counts, limits), indent=2) + "\n")
        print(f"ratchets: recorded in {RATCHETS.relative_to(ROOT)}")
        return 0
    fails, falls = arch_ratchets.compare(counts, limits)
    for line in falls:
        print(f"ratchet fell (record it with --tighten): {line}")
    for line in fails:
        print(f"RATCHET: {line}")
    if fails:
        return 1
    print(f"ratchets: {len(counts) - 1} counts and {len(counts['big_files'])} big files held")
    return 0


def self_test():
    """Copy the scanned Rust sources (harness crates, aui's src) into a temp
    tree, check the copy holds every ratchet, then plant one defect per
    ratchet and expect exactly that ratchet to fail."""
    tmp = Path(tempfile.mkdtemp())
    try:
        harness, aui = tmp / "harness", tmp / "agentic-ui"
        for src, dst in ((ROOT / "crates", harness / "crates"), (AUI / "crates" / "aui" / "src", aui / "crates" / "aui" / "src")):
            shutil.copytree(src, dst, ignore=lambda d, names: [n for n in names if n == "target" or (os.path.isfile(os.path.join(d, n)) and not n.endswith(".rs"))])
        limits = json.loads(RATCHETS.read_text())
        base = arch_ratchets.measure(harness, aui)
        fails, _ = arch_ratchets.compare(base, limits)
        ok = not fails
        print(f"self-test: the copy holds every ratchet: {'ok' if ok else fails}")
        for key, (rel, anchor, text) in arch_ratchets.PLANTS.items():
            path = harness / rel
            before = path.read_text() if path.exists() else None
            path.write_text(before.replace(anchor, text, 1) if anchor else (before or "") + text)
            fails, _ = arch_ratchets.compare(arch_ratchets.measure(harness, aui), limits)
            caught = any(f.startswith(key) for f in fails)
            print(f"self-test: planted {key}: {'caught' if caught else 'MISSED'} ({len(fails)} failure(s))")
            ok &= caught
            if before is None:
                path.unlink()
            else:
                path.write_text(before)
        print("self-test: PASS" if ok else "self-test: FAIL")
        return 0 if ok else 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tighten", action="store_true", help="record the measured counts where they fell")
    ap.add_argument("--self-test", action="store_true")
    a = ap.parse_args()
    if a.self_test:
        return self_test()
    return links() | ratchets(a.tighten)


if __name__ == "__main__":
    raise SystemExit(main())
