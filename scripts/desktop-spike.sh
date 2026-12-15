#!/usr/bin/env bash
# Builds the computer-use spike: baaz-desktop (release) inside its own
# signed .app, so macOS attaches Accessibility and Screen Recording to
# that .app and not to a terminal. Prints the .app path.
#   BAAZ_SIGN_IDENTITY=<Apple Development identity> scripts/desktop-spike.sh
# Read the identity with `security find-identity -v -p codesigning`; it is
# never written into the repo. Without it the script stops (exit 3): an
# ad-hoc signature changes on every build, so a grant would not survive.
# Build once: the live tests drive the .app over files, so a test change
# needs no rebuild (a rebuild may need the grant again).
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
if [ -z "${BAAZ_SIGN_IDENTITY:-}" ]; then
  echo "desktop-spike: BAAZ_SIGN_IDENTITY is not set (needs the Apple Development certificate)" >&2
  exit 3
fi
out="${DESKTOP_SPIKE_OUT:-$root/target/cu0}"
app="$out/BaazDesktopSpike.app"
(cd "$root/crates/desktop-driver" && cargo build --release --locked >&2)
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$root/crates/desktop-driver/target/release/baaz-desktop" "$app/Contents/MacOS/BaazDesktopSpike"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>sh.baaz.desktop-spike</string>
  <key>CFBundleName</key><string>Baaz Desktop Spike</string>
  <key>CFBundleExecutable</key><string>BaazDesktopSpike</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.0.1</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
</dict>
</plist>
PLIST
# Hardened runtime stays off for the spike.
codesign --force --sign "$BAAZ_SIGN_IDENTITY" "$app" >&2
echo "$app"
