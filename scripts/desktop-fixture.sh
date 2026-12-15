#!/usr/bin/env bash
# Builds the desktop-tools test target, BaazFixture.app, from
# fixtures/desktop-app/BaazFixture.swift and prints the .app path.
# Ad-hoc signed: it is the app being driven, so it needs no permissions.
#   scripts/desktop-fixture.sh            -> target/desktop-fixture/BaazFixture.app
#   DESKTOP_FIXTURE_OUT=<dir> scripts/desktop-fixture.sh
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
src="$root/fixtures/desktop-app/BaazFixture.swift"
out="${DESKTOP_FIXTURE_OUT:-$root/target/desktop-fixture}"
app="$out/BaazFixture.app"
exe="$app/Contents/MacOS/BaazFixture"
plist="$app/Contents/Info.plist"

if [ -x "$exe" ] && [ -f "$plist" ] && [ "$exe" -nt "$src" ] && [ "$exe" -nt "$0" ]; then
  echo "$app"; exit 0
fi

mkdir -p "$app/Contents/MacOS"
swiftc -parse-as-library -O -o "$exe.tmp" "$src" >&2
mv "$exe.tmp" "$exe"
cat > "$plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>sh.baaz.fixture</string>
  <key>CFBundleName</key><string>Baaz Fixture</string>
  <key>CFBundleExecutable</key><string>BaazFixture</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST
codesign --force --sign - "$app" >&2
echo "$app"
