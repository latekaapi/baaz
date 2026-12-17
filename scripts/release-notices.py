#!/usr/bin/env python3
"""Build one readable local notice file for both Cargo workspaces and the embedded browser."""
from collections import defaultdict
from hashlib import sha256
from html import unescape
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tomllib

# These packages omit the upstream MIT file. Use the revision recorded in
# the published crate, and verify the contents before adding the attribution.
SUPPLEMENTS = {
    "objc-sys-0.3.5": ("LICENSE.txt", "e353f37b12aefbb9f9b29490e837cfee05d9bda70804b3562839a3285c1df1e5"),
    "objc2-0.5.2": ("LICENSE.txt", "e353f37b12aefbb9f9b29490e837cfee05d9bda70804b3562839a3285c1df1e5"),
    "objc2-app-kit-0.2.2": ("LICENSE.txt", "e353f37b12aefbb9f9b29490e837cfee05d9bda70804b3562839a3285c1df1e5"),
    "objc2-foundation-0.2.2": ("LICENSE.txt", "e353f37b12aefbb9f9b29490e837cfee05d9bda70804b3562839a3285c1df1e5"),
    "pulp-wasm-simd-flag": ("LICENSE", "d64f878c89bd5f1e5ada7e4aad57690b122727cf5229b7b87ea1980c188da1d9"),
    "rust-i18n-macro": ("LICENSE", "d6fde6c28ecbccfc7f6d97c0badbb14bbea2cc8f5e81a8c1537204bdfed9a6d5"),
    "rust-i18n-support": ("LICENSE", "d6fde6c28ecbccfc7f6d97c0badbb14bbea2cc8f5e81a8c1537204bdfed9a6d5"),
    "taffy": ("LICENSE", "f97daf1a0124413dccf399a4e6626b4b74acd05282f80b6d64ac82225650b77a"),
    "tree-sitter-bash": ("LICENSE", "49bf33cf78ef5897e4e161ce1517df7de1ae5042a65b6bcfd44401e0fc606559"),
    "tree-sitter-json": ("LICENSE", "2e0110e07abef7c2548b26ec9d6969775617ca539a0dc8dbeeb14d6452c711d1"),
    "tree-sitter-python": ("LICENSE", "d724405ce238a22c0d35769c5a36b386ad5958192efe8bbb304fb2896254575f"),
    "tree-sitter-typescript": ("LICENSE", "49bf33cf78ef5897e4e161ce1517df7de1ae5042a65b6bcfd44401e0fc606559"),
}


def supplement(pkg, root):
    spec = SUPPLEMENTS.get(f"{pkg['name']}-{pkg['version']}", SUPPLEMENTS.get(pkg["name"]))
    if not spec:
        return None
    file, digest = spec
    cache = Path("target/check/licenses") / digest
    if not cache.is_file():
        repo = pkg["repository"].removeprefix("https://github.com/").rstrip("/")
        rev = json.loads((root / ".cargo_vcs_info.json").read_text())["git"]["sha1"]
        if not re.fullmatch(r"[\w.-]+/[\w.-]+", repo) or not re.fullmatch("[0-9a-f]{40}", rev):
            sys.exit(f"Invalid upstream for {pkg['name']}")
        data = subprocess.check_output(["curl", "-qfsS", "--max-time", "30", "--retry", "2",
                                        f"https://raw.githubusercontent.com/{repo}/{rev}/{file}"])
    else:
        data = cache.read_bytes()
    if sha256(data).hexdigest() != digest:
        sys.exit(f"License checksum mismatch for {pkg['name']}")
    cache.parent.mkdir(parents=True, exist_ok=True)
    cache.write_bytes(data)
    return data.decode()


def graph(*options):
    raw = subprocess.check_output(["cargo", "about", "generate", "--locked", "--offline", "--fail",
                                   "--format", "json", "-c", "scripts/about.toml", *options])
    return json.loads(raw)


def package_name(pkg):
    return f"{pkg['name']} v{pkg['version']}"


def notices(app, bridge, helper, cef):
    texts = {}
    refs = defaultdict(set)
    packages = {}
    for scan in (app, bridge, helper):
        for entry in scan["crates"]:
            pkg = entry["package"]
            packages[package_name(pkg)] = pkg
        for lic in scan["licenses"]:
            if not lic["text"].strip():
                sys.exit(f"Missing license text for {lic['id']}")
            key = lic["id"], lic["text"].strip()
            index = texts.setdefault(key, len(texts) + 1)
            for user in lic["used_by"]:
                refs[package_name(user["crate"])].add(index)

    yield "Baaz third-party notices\n\nRust packages | declared licenses | text numbers"
    extras = defaultdict(set)
    for name, pkg in sorted(packages.items()):
        if not refs[name] or not pkg["license"]:
            sys.exit(f"Missing attribution for {name}")
        numbers = ", ".join(str(i) for i in sorted(refs[name]))
        # Preserve the declared expression (including legacy slash notation)
        # for a direct comparison with cargo tree. Inherit workspace licenses.
        declared = tomllib.loads(Path(pkg["manifest_path"]).read_text())["package"].get("license")
        license_id = declared if isinstance(declared, str) else pkg["license"]
        yield f"{name} | {license_id} | {numbers}"
        root = Path(pkg["manifest_path"]).parent
        if pkg["name"] == "aui-tokens":
            library = root.parents[1]
            for file in (library / "LICENSE", library / "THIRD-PARTY-NOTICES.md",
                         root / "fonts/OFL.txt", root / "fonts/Inter-OFL.txt"):
                extras[file.read_text().strip()].add(name)
        if pkg["authors"]:
            yield "    " + ", ".join(pkg["authors"])
        if pkg["source"] and pkg["source"].startswith("registry+") and "MPL-2.0" in pkg["license"]:
            yield f"    Source code: https://crates.io/api/v1/crates/{pkg['name']}/{pkg['version']}/download"
        for f in root.iterdir():
            if f.is_file() and f.name.upper().startswith(("NOTICE", "COPYRIGHT", "LICENSE", "COPYING")):
                extras[f.read_text().strip()].add(name)
        if more := supplement(pkg, root):
            extras[more.strip()].add(name)

    for (license_id, text), index in texts.items():
        yield f"\n[{index}] {license_id}\n\n{text}"
    yield "\nAdditional notices\n\n" + Path("LICENSE").read_text().strip()
    printed = {t for _, t in texts}
    for text, owners in sorted(extras.items()):
        if text and text not in printed:
            yield "\n" + ", ".join(sorted(owners)) + "\n\n" + text
    yield "\nChromium Embedded Framework\n\n" + (cef / "LICENSE.txt").read_text()
    yield "Chromium credits\nhttps://source.chromium.org/chromium"
    html = (cef / "CREDITS.html").read_text()
    entries = re.findall(r'<span class="title">(.*?)</span>.*?<pre>(.*?)</pre>', html, re.S)
    if not entries or len(entries) != html.count('<div class="product">'):
        sys.exit("Could not extract every Chromium credit")
    for title, license_text in entries:
        yield "\n" + unescape(title) + "\n\n" + unescape(license_text)


if __name__ == "__main__":
    dest = Path(sys.argv[1])
    cef = Path(os.environ["CEF_PATH"])
    # The shipped binaries only, not the whole workspace: a member that never
    # ships (baaz-remote-sim, a test tool) must not appear in the notices.
    app = graph("--manifest-path", "crates/baaz/Cargo.toml", "--no-default-features", "--features", "cef")
    bridge = graph("--manifest-path", "crates/mcp-bridge/Cargo.toml", "--no-default-features")
    helper = graph("--manifest-path", "crates/baaz-cef-helper/Cargo.toml")
    content = "\n".join(notices(app, bridge, helper, cef))
    if "/Users/" in content:
        sys.exit("Local path in generated notices")
    (dest / "THIRD-PARTY-NOTICES").write_text(content)
    shutil.copyfile(cef / "CREDITS.html", dest / "CREDITS.html")
