"""Integrity checks for the checked-in UI probe inputs and capture generators."""
import json
import runpy
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]


class FixtureAssets(unittest.TestCase):
    def test_sidebar_rows_refer_to_the_fixture_workspaces(self):
        workspaces = set()
        for name in ("projects", "populated", "pr", "stress", "rowb", "titles"):
            rows = json.loads((ROOT / f"fixtures/sidebar/{name}.json").read_text())
            ids = [row["sessionId"] for row in rows]
            self.assertTrue(ids)
            self.assertEqual(len(ids), len(set(ids)))
            workspaces.update(row["workspaceRoot"] for row in rows
                              if row["workspaceRoot"].startswith("fixtures/"))
        self.assertEqual(workspaces, {"fixtures/ws/acme-web", "fixtures/ws/acme-internal", "fixtures/ws/notes"})
        for workspace in workspaces:
            self.assertEqual((ROOT / workspace / ".keep").read_bytes(), b"")

    def test_chrome_profile_bookmarks_and_history(self):
        root = ROOT / "fixtures/chrome-profile"
        profiles = json.loads((root / "Local State").read_text())["profile"]["info_cache"]
        self.assertEqual(set(profiles), {"Default", "Profile 1"})
        for directory in profiles:
            bookmarks = json.loads((root / directory / "Bookmarks").read_text())
            self.assertTrue(bookmarks["roots"]["bookmark_bar"]["children"])
        with sqlite3.connect((root / "Default/History").as_uri() + "?mode=ro", uri=True) as db:
            self.assertGreater(db.execute("SELECT count(*) FROM urls").fetchone()[0], 0)

    def test_screenshot_capture_names_its_png(self):
        path = "fixtures/claude-code/synthetic-browser-shot.png"
        capture = (ROOT / "fixtures/claude-code/synthetic-browser-shot.jsonl").read_text()
        self.assertIn(path, capture)
        self.assertEqual((ROOT / path).read_bytes()[:8], bytes.fromhex("89504e470d0a1a0a"))

    def test_desktop_screenshot_capture_names_its_jpeg(self):
        path = "fixtures/claude-code/synthetic-desktop-shot.jpg"
        capture = (ROOT / "fixtures/claude-code/synthetic-desktop-shot.jsonl").read_text()
        self.assertIn(path, capture)
        self.assertIn("mcp__baaz__desktop_screenshot", capture)
        self.assertEqual((ROOT / path).read_bytes()[:3], bytes.fromhex("ffd8ff"))

    def test_files_views_ignore_checkout_metadata_and_unrelated_names(self):
        # The adapter sets its temporary root on import. Run a copy beside
        # unrelated checkout files and restore the test runner's tempdir.
        with tempfile.TemporaryDirectory() as temp, patch.object(tempfile, "tempdir", temp):
            checkout = Path(temp) / "harness"
            script = checkout / "scripts/uiprobe.py"
            script.parent.mkdir(parents=True)
            shutil.copyfile(ROOT / "scripts/uiprobe.py", script)
            shutil.copytree(ROOT / "fixtures/sidebar", checkout / "fixtures/sidebar")
            for name in (".DS_Store", "unrelated.txt"):
                (checkout / name).touch()
            probe = runpy.run_path(str(script))
            for name in ("right-files", "pane-show-files", "right-changes-lower-files"):
                with self.subTest(entry=name):
                    args = probe["boot"](name, "shot")
                    self.assertIn("--no-connect", args)
                    root = Path(args[args.index("--workspace") + 1] if "--workspace" in args else probe["REPO"])
                    items = list(root.iterdir())
                    self.assertNotIn(".DS_Store", {item.name for item in items})
                    self.assertNotIn("unrelated.txt", {item.name for item in items})
                    self.assertTrue(root.resolve().is_relative_to(Path(probe["RUN_TMP"]).resolve()))
                    self.assertEqual(root.name, "harness")
                    self.assertEqual(len(items), 26)
                    self.assertTrue(all(not p.is_symlink() for p in items))
                    self.assertTrue(all(p.is_dir() or p.stat().st_size == 0 for p in items))
                    self.assertEqual({p.name for p in items if p.is_dir()}, {
                        ".cargo", ".claude", ".github", ".impeccable", ".relay", "assets", "crates",
                        "design", "docs", "fixtures", "schemas", "scripts", "spikes",
                    })
                    self.assertEqual({p.name for p in items if p.is_file()}, {
                        ".dev.env", ".env", ".gitignore", ".private-names", "CHANGELOG.md", "CLAUDE.md",
                        "CONTRIBUTING.md", "Cargo.lock", "Cargo.toml", "LICENSE", "README.md",
                        "uiprobe.json", "workspace-explainer.html",
                    })
                    if name != "right-files":
                        self.assertTrue(args[args.index("--steps") + 1].startswith(probe["_ADOPT"] + ";"))

    def test_generated_captures_are_reproducible(self):
        with tempfile.TemporaryDirectory() as temp:
            for stem in ("full", "stress-300", "stress-hetero"):
                generator = ROOT / f"fixtures/msp/make-{stem}.py"
                capture = ROOT / f"fixtures/msp/synthetic-{stem}.jsonl"
                output = Path(temp) / capture.name
                subprocess.run([sys.executable, generator, "--out", output], cwd=ROOT, check=True)
                self.assertEqual(output.read_bytes(), capture.read_bytes(), capture.name)


if __name__ == "__main__":
    unittest.main()
