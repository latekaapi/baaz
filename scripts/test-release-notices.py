#!/usr/bin/env python3
"""Check a packaged app against the release target and both locked graphs."""
from pathlib import Path
import os
import re
import subprocess
import sys

if not __debug__:
    sys.exit("Notice verification requires assertions")

resources = Path(sys.argv[1]) / "Contents/Resources"
cef = Path(os.environ["CEF_PATH"])
text = (resources / "THIRD-PARTY-NOTICES").read_text()
assert (resources / "CREDITS.html").read_bytes() == (cef / "CREDITS.html").read_bytes()
assert (cef / "LICENSE.txt").read_text().strip() in text
assert "/Users/" not in text
for label in ("Inter Project Authors", "Geist Project Authors", "Lucide", "Feather", "Chromium"):
    assert label in text, label

packages = set()
for args in (["-p", "baaz", "-p", "mcp-bridge", "--no-default-features", "--features", "baaz/cef"],
             ["--manifest-path", "crates/baaz-cef-helper/Cargo.toml"]):
    lines = subprocess.check_output([
        "cargo", "tree", "--locked", "--offline", "--target", "aarch64-apple-darwin", "--edges", "normal,build",
        "--prefix", "none", "--format", "{p}|{l}", *args,
    ], text=True)
    for line in lines.splitlines():
        if not line:  # Cargo separates the application and bridge trees with a blank line.
            continue
        package, license = line.removesuffix(" (*)").split("|")
        packages.add((" ".join(package.split()[:2]), license))

entries = dict(re.findall(r"^(.+? v\S+ \| [^\n|]+) \| ([\d, ]+)$", text, re.M))
texts = dict(re.findall(r"^\[(\d+)\] ([\w.-]+)\n\n(?=\S)", text, re.M))
if not packages or not texts or len(entries) != len(packages):
    sys.exit("Empty dependency or license list")
for package, license in packages:
    assert license and f"{package} | {license} | " in text, (package, license)
    indices = entries[f"{package} | {license}"].split(", ")
    included = {texts[i] for i in indices}
    for group in license.split(" AND "):
        assert included.intersection(re.findall(r"[\w.-]+", group)), (package, group, included)
print(f"{len(packages)} crates, {len({lic for _, lic in packages})} license expressions, fonts, icons and CEF covered")
