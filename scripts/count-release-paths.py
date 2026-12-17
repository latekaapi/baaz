#!/usr/bin/env python3
"""Count unapproved home paths, including bytes outside universal binary slices."""
import hashlib
import mmap
from pathlib import Path
import plistlib
import struct
import sys


NAME = "Chromium Embedded Framework"
BINARY = Path("Contents/Frameworks") / (NAME + ".framework") / NAME
DIGEST = "da45eaa99334ad0779914f2f4f6d9484f4b06102683ff35c5350bcd1c91f53ad"


def pinned(image):
    # The fingerprint covers the verified macOS arm64 CEF 158.0.7 archive.
    # The load commands are at fixed offsets in this build. Signing changes
    # the signature and three size fields in mach-o/loader.h. Validate the
    # sizes against the actual file before excluding them from the digest.
    linkedit = 3680
    signature = 10304
    if len(image) < signature + 16:
        return False
    cmd, size, start, length = struct.unpack_from("<IIII", image, signature)
    if (cmd, size, start) != (0x1D, 16, 243887904) or not length or start + length != len(image):
        return False
    vm_size, offset, file_size = struct.unpack_from("<QQQ", image, linkedit + 32)
    if offset + file_size != len(image) or vm_size != (file_size + 16383) // 16384 * 16384:
        return False

    digest = hashlib.sha256()
    data = memoryview(image)
    digest.update(data[:linkedit + 32])
    digest.update(data[linkedit + 40:linkedit + 48])
    digest.update(data[linkedit + 56:signature + 12])
    digest.update(data[signature + 16:start])
    return digest.hexdigest() == DIGEST


def recognized(path, image):
    if path != BINARY:
        return False
    with (path.parent / "Resources/Info.plist").open("rb") as source:
        info = plistlib.load(source)
    if (info.get("CFBundleIdentifier"), info.get("CFBundleShortVersionString")) != (
        "org.cef.framework", "158.0.7.0"
    ):
        return False
    return pinned(image)


# A fixed macOS system location, not anyone's home: cua-driver's app-search
# roots (APP_DIRECTORY_PREFIXES in libs/cua-driver/rust/crates/platform-macos/
# src/apps/mod.rs at the pinned rev c41cbc0c) are compiled into baaz-desktop.
# Only these exact bytes are skipped; every other "/Users/" still counts.
SYSTEM_LITERAL = b"/Users/Shared/Applications/"


def unapproved(path, scanned, bare):
    # On a universal binary, strings can skip data after the last slice.
    # Include the entire file in this second count, even the signature.
    with path.open("rb") as source, mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ) as image:
        first = pos = image.find(b"/Users/")
        count = 0
        while pos >= 0:
            if image[pos:pos + len(SYSTEM_LITERAL)] != SYSTEM_LITERAL:
                count += 1
            pos = image.find(b"/Users/", pos + 1)
        if scanned == bare == count == 1 and first > 0:
            if image[first - 1:first + 8] == b"\0/Users/\0" and recognized(path, image):
                print("Verified one standalone root literal in the pinned CEF framework", file=sys.stderr)
                return 0
        return max(count, scanned)


if __name__ == "__main__":
    hits, literals = map(int, sys.argv[2].split())
    print(unapproved(Path(sys.argv[1]), hits, literals))
