#!/bin/bash
# Checks scripts/sign-local.sh: two builds of one app whose code differs
# must carry the same designated requirement, and it must name the team
# (Team ID), not a code hash, so
# macOS keeps the app's Accessibility and Screen Recording grants across
# rebuilds. An ad hoc signature pins the code hash instead and fails here.
#
#   BAAZ_SIGN_IDENTITY=<from security find-identity> scripts/test-sign-local.sh
#
# Without BAAZ_SIGN_IDENTITY it checks only that the ad hoc fallback signs and
# says the requirement differs per build (exit 0, nothing to keep).
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/sign-local.XXXXXX")"
trap 'rm -rf "$work"' EXIT

build() { # build <n>: a one-file app whose code differs per n
    local app="$work/$1/Probe.app"
    mkdir -p "$app/Contents/MacOS"
    printf 'int main(void) { return %s; }\n' "$1" > "$work/$1/main.c"
    cc -o "$app/Contents/MacOS/Probe" "$work/$1/main.c"
    cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>sh.baaz.sign-probe</string>
  <key>CFBundleExecutable</key><string>Probe</string>
  <key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>
PLIST
    "$root/scripts/sign-local.sh" "$app"
    codesign --verify --strict "$app"
    # An implicit requirement prints as `# designated => …`.
    codesign -d -r- "$app" 2>&1 | sed -n 's/^#* *designated => //p'
}

first="$(build 1)"
second="$(build 2)"
[ -n "$first" ] && [ -n "$second" ] || { echo "test-sign-local: no designated requirement read" >&2; exit 1; }
if [ -z "${BAAZ_SIGN_IDENTITY:-}" ]; then
    [ "$first" != "$second" ] || { echo "test-sign-local: ad hoc builds should differ by code hash" >&2; exit 1; }
    echo "test-sign-local: ad hoc fallback signs; set BAAZ_SIGN_IDENTITY to check a stable requirement"
    exit 0
fi
[ "$first" = "$second" ] || { echo "test-sign-local: the requirement changed between builds" >&2; exit 1; }
case "$first" in
    *'certificate leaf[subject.OU]'*) echo "test-sign-local: one requirement across builds, naming the team" ;;
    *) echo "test-sign-local: the requirement names no team" >&2; exit 1 ;;
esac
