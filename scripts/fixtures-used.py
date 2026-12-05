#!/usr/bin/env python3
"""List fixture files and the tests that read them. Exit 1 for any unread file."""
import re
import sys
import unittest
from pathlib import Path
from urllib.parse import unquote, urlsplit

sys.dont_write_bytecode = True
from test_fixture_assets import FixtureAssets, ROOT


def rust_readers(files, readers):
    # include_str!/include_bytes! are resolved relative to the Rust source.
    # Runtime test paths are relative to the crate's CARGO_MANIFEST_DIR.
    for source in (ROOT / "crates").rglob("*.rs"):
        if "fixtures" in source.parts:
            continue
        code = re.sub(r"(?m)^\s*//.*$", "", source.read_text())
        crate = ROOT / "crates" / source.relative_to(ROOT / "crates").parts[0]
        if "tests" not in source.parts:
            tests = code.partition("#[cfg(test)]")[2]
            # The PR and MCP listing tests call production fixture loaders.
            for helper in ("pr_fixture", "mcp_listing"):
                if re.search(rf"\b{helper}\(", tests):
                    body = re.search(rf"(?ms)^pub fn {helper}\(.*?^\}}", code)
                    if body:
                        tests += "\n" + body[0]
            code = tests
        manifest_includes = re.findall(
            r'(?:include_(?:str|bytes)!|fs::copy)\(concat!\(env!\("CARGO_MANIFEST_DIR"\),\s*"/([^"]+)"', code)
        for name in manifest_includes:
            path = (crate / name).resolve()
            if path in files:
                readers[path] = source
        for name in re.findall(r'include_(?:str|bytes)!\(\s*"([^"]+)"', code):
            path = (source.parent / name).resolve()
            if path in files:
                readers[path] = source
        # Test launchers pass these manifest-relative paths to the interpreter.
        # A temporary directory can contain the same name as a fixture.
        for name in re.findall(
            r'(?:Path::new|PathBuf::from)\(env!\("CARGO_MANIFEST_DIR"\)\)\s*\.join\("([^"]+)"\)', code
        ):
            path = (crate / name).resolve()
            if path in files:
                readers[path] = source

        # Helpers that join a literal filename to their fixture directory.
        for directory, helper in [
            ("../../fixtures/codex", "fixture_lines"),
            ("../../fixtures/output-filter", "fixture"),
            ("tests/fixtures/conformance", "hand_written"),
            ("tests/fixtures/conformance/planted", "planted"),
            ("tests/fixtures/skills", "read_fixture"),
            ("tests/fixtures/skills", "fixture"),
        ]:
            if directory not in code or f"fn {helper}(" not in code:
                continue
            for name in re.findall(rf'\b{helper}\("([^"]+)"\)', code):
                path = (crate / directory / name).resolve()
                if path in files:
                    readers[path] = source

    # conformance/replay.rs enumerates immediate .jsonl children, for each
    # adapter named in a jsonl("directory") call. Subfolders are not swept.
    replay = ROOT / "crates/baaz/tests/conformance/replay.rs"
    code = replay.read_text()
    if 'std::fs::read_dir(&root)' in code and 'ext == "jsonl"' in code:
        for directory in re.findall(r'\bjsonl\("([^"]+)"\)', code):
            for path in (ROOT / "fixtures" / directory).glob("*.jsonl"):
                readers[path] = replay


def main():
    roots = [ROOT / "fixtures", *ROOT.glob("**/tests/fixtures")]
    files = {path for root in roots for path in root.rglob("*") if path.is_file()}
    readers = {}
    rust_readers(files, readers)

    # The asset tests also open generated paths, SQLite URIs, and Python
    # scripts as subprocesses. Record those concrete inputs while they run.
    def opened(event, args):
        if event == "open" and isinstance(args[0], (str, bytes)):
            name = args[0]
        elif event == "sqlite3.connect":
            name = unquote(urlsplit(args[0]).path)
        elif event == "subprocess.Popen" and args[0] == sys.executable:
            name = args[1][1]
        else:
            return
        if isinstance(name, bytes):
            name = name.decode(errors="surrogateescape")
        path = Path(name)
        if path in files:
            readers[path] = ROOT / "scripts/test_fixture_assets.py"

    sys.addaudithook(opened)
    tests = unittest.defaultTestLoader.loadTestsFromTestCase(FixtureAssets)
    result = unittest.TextTestRunner().run(tests)
    for path in sorted(files):
        reader = readers.get(path)
        print(f"{path.relative_to(ROOT)}  {reader.relative_to(ROOT) if reader else 'UNREAD'}")
    return bool(files - readers.keys()) or not result.wasSuccessful()


if __name__ == "__main__":
    sys.exit(main())
