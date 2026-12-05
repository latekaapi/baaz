"""Integrity checks for the checked-in UI probe inputs and capture generators."""
import json
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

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
