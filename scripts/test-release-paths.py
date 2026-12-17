#!/usr/bin/env python3
"""Test the release path scan on disposable Mach-O copies. Requires the pinned CEF."""
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
GATE = ROOT / "scripts/check-release-paths.sh"
NAME = "Chromium Embedded Framework"
SOURCE = Path(os.environ.get("CEF_PATH", ROOT / "target/check/cef")) / (NAME + ".framework")


class PathScan(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "Baaz.app"
        self.framework = self.root / "Contents/Frameworks" / SOURCE.name
        self.info = self.framework / "Resources/Info.plist"
        self.info.parent.mkdir(parents=True)
        self.binary = self.framework / NAME
        self.other = self.root / "Contents/MacOS/Nested Tool"
        self.other.parent.mkdir(parents=True)

    def cef(self):
        shutil.copyfile(SOURCE / NAME, self.binary)
        shutil.copyfile(SOURCE / "Resources/Info.plist", self.info)

    def scan(self, code):
        result = subprocess.run([GATE, self.root], capture_output=True, text=True)
        log = result.stdout + result.stderr
        self.assertNotIn("private-fixture", log)
        self.assertEqual(result.returncode, code, log)
        return log

    def test_one_literal_in_pinned_framework(self):
        self.cef()
        self.scan(0)

    def test_unrelated_binary_with_no_matches(self):
        shutil.copyfile("/usr/bin/true", self.other)
        self.scan(0)

    def test_missing_payload(self):
        self.scan(1)

    def test_root_literal_in_another_binary(self):
        shutil.copyfile("/usr/bin/true", self.other)
        with self.other.open("ab") as out:
            out.write(b"\0/Users/\0")
        self.scan(1)

    def test_another_path_in_a_nested_binary(self):
        self.cef()
        shutil.copyfile("/usr/bin/true", self.other)
        with self.other.open("ab") as out:
            out.write(b"\0path=/Users/private-fixture/src/code.rs\0")
        self.scan(1)

    def test_second_literal_in_framework(self):
        self.cef()
        with self.binary.open("ab") as out:
            out.write(b"\0/Users/\0")
        self.scan(1)

    def test_path_in_place_of_literal(self):
        self.cef()
        with self.binary.open("r+b") as out:
            start = out.read().index(b"\0/Users/\0") + 1
            out.seek(start)
            out.write(b"/Users/private-fixture/src/code.rs\0")
        self.scan(1)

    def test_right_name_but_different_binary(self):
        self.cef()
        with self.binary.open("r+b") as out:
            out.seek(16384)
            byte = out.read(1)[0]
            out.seek(16384)
            out.write(bytes([byte ^ 1]))
        self.scan(1)

    def test_right_binary_but_different_version(self):
        self.cef()
        info = plistlib.loads(self.info.read_bytes())
        info["CFBundleShortVersionString"] = "0.0.1"
        self.info.write_bytes(plistlib.dumps(info))
        self.scan(1)

    def test_right_framework_in_the_wrong_location(self):
        self.cef()
        self.framework.rename(self.other.parent / SOURCE.name)
        self.scan(1)

    def test_right_binary_but_different_bundle_id(self):
        self.cef()
        info = plistlib.loads(self.info.read_bytes())
        info["CFBundleIdentifier"] = "org.example.another"
        self.info.write_bytes(plistlib.dumps(info))
        self.scan(1)

    def test_extra_path_in_signature_area(self):
        self.cef()
        with self.binary.open("r+b") as out:
            out.seek(-128, os.SEEK_END)
            out.write(b"\0/Users/private-fixture/src/code.rs\0")
        self.scan(1)

    def test_non_ascii_suffix_does_not_count_as_a_bare_root(self):
        self.cef()
        with self.binary.open("r+b") as out:
            start = out.read().index(b"\0/Users/\0") + 1
            out.seek(start)
            out.write("/Users/é/private-fixture\0".encode())
        self.scan(1)

    def test_app_search_literal_in_the_driver(self):
        shutil.copyfile("/usr/bin/true", self.other)
        with self.other.open("ab") as out:
            out.write(b"\0/System/Applications//Users/Shared/Applications//opt/homebrew-cask/Caskroom/\0")
        self.scan(0)

    def test_other_shared_path_still_counts(self):
        shutil.copyfile("/usr/bin/true", self.other)
        with self.other.open("ab") as out:
            out.write(b"\0/Users/Shared/private-fixture/code.rs\0")
        self.scan(1)

    def test_shorter_app_search_literal_still_counts(self):
        shutil.copyfile("/usr/bin/true", self.other)
        with self.other.open("ab") as out:
            out.write(b"\0/Users/Shared/Applications\0")
        self.scan(1)

    def test_home_path_beside_the_app_search_literal_still_counts(self):
        shutil.copyfile("/usr/bin/true", self.other)
        with self.other.open("ab") as out:
            out.write(b"\0/Users/Shared/Applications//Users/private-fixture/src/code.rs\0")
        self.scan(1)

    def test_scanner_failure_propagates(self):
        shutil.copyfile("/usr/bin/true", self.other)
        tool = self.root.parent / "strings"
        tool.write_text("#!/bin/sh\nexit 77\n")
        tool.chmod(0o700)
        env = dict(os.environ, PATH=str(tool.parent) + ":" + os.environ["PATH"])
        result = subprocess.run([GATE, self.root], env=env, capture_output=True)
        self.assertEqual(result.returncode, 77)


if __name__ == "__main__":
    unittest.main(verbosity=2)
