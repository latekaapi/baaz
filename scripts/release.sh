#!/bin/bash
# Usage: scripts/release.sh --dry-run (local check identity) or --distribute
# (Developer ID, Apple notary service and Gatekeeper). Nothing is uploaded
# or installed by a dry run. Both paths build from the checked-out sources.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
fail() { echo "release: $*" >&2; exit 1; }
[[ $# == 1 && ( $1 == --dry-run || $1 == --distribute ) ]] || fail "use --dry-run or --distribute"
[[ $(uname -sm) == "Darwin arm64" ]] || fail "build natively on Apple silicon"
id=-
timestamp=--timestamp=none
suffix=-dry-run
if [[ $1 == --distribute ]]; then
    id=$(security find-identity -v -p codesigning | awk '/"Developer ID Application:/ {print $2}')
    [[ $id =~ ^[A-Fa-f0-9]{40}$ ]] || fail "need exactly one valid Developer ID Application signing identity"
    timestamp=--timestamp
    suffix=
fi
export CARGO_TARGET_DIR="$root/target"
export CEF_PATH="${CEF_PATH:-$root/target/check/cef}"
export MACOSX_DEPLOYMENT_TARGET=14.0
# Apply the same remaps to Baaz, the bridge and the standalone helper.
# rustc uses the last match. Cargo's encoded form preserves spaces in paths.
flags=("--remap-path-prefix=$HOME=/build" "--remap-path-prefix=$HOME/.cargo=/cargo"
       "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo" "--remap-path-prefix=$root=/src/baaz")
export RUSTFLAGS="${flags[*]}"
export CARGO_ENCODED_RUSTFLAGS
CARGO_ENCODED_RUSTFLAGS=$(IFS=$'\x1f'; printf '%s' "${flags[*]}")
mkdir -p target/check
stage=$(mktemp -d "$root/target/check/release.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
scripts/baaz-check.sh build --stage "$stage"
app="$stage/image/Baaz.app"
contents="$app/Contents"
fw="$contents/Frameworks"
cef="$fw/Chromium Embedded Framework.framework"
plist="$contents/Info.plist"
version=$(plutil -extract CFBundleShortVersionString raw "$plist")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "invalid bundle version"
[[ -d $cef && $(plutil -extract CFBundleIdentifier raw "$plist") == sh.baaz.check ]] || fail "unexpected payload"

# Include attribution before any bundle is sealed, and check it against
# Cargo's own view of the release dependencies.
python3 scripts/release-notices.py "$contents/Resources"
python3 scripts/test-release-notices.py "$app"

# The isolated production image gets its own identifiers before signing.
if [[ $id != - ]]; then
    # Signed builds use the browser's real Safe Storage, as expected by main.
    plutil -insert LSEnvironment.BAAZ_CEF_KEYCHAIN -string 1 "$plist"
    for info in "$plist" "$fw"/Baaz\ Helper*.app/Contents/Info.plist; do
        name=$(plutil -extract CFBundleIdentifier raw "$info")
        [[ $name == sh.baaz.check* ]] || fail "unexpected bundle ID"
        plutil -replace CFBundleIdentifier -string "sh.baaz.app${name#sh.baaz.check}" "$info"
    done
fi

# The browser can request camera and microphone access for a page, subject
# to the site permission prompt and macOS consent. No other device grants.
media="$stage/media.plist"
plutil -create xml1 "$media"
plutil -insert com\\.apple\\.security\\.device\\.camera -bool true "$media"
plutil -insert com\\.apple\\.security\\.device\\.audio-input -bool true "$media"
plutil -insert NSCameraUsageDescription -string "A page in Baaz's browser asked for the camera." "$plist"
plutil -insert NSMicrophoneUsageDescription -string "A page in Baaz's browser asked for the microphone." "$plist"
# Chromium 158 uses MAP_JIT for V8 in the renderer and generated GPU code.
# See chromiumembedded/cef docs/code_signing.md and chrome/app/helper-*-entitlements.plist.
jit="$stage/jit.plist"
plutil -create xml1 "$jit"
plutil -insert com\\.apple\\.security\\.cs\\.allow-jit -bool true "$jit"

# Ad hoc code has no team ID. dyld refuses to map the bundled CEF in
# any process that loads it, even when all signatures verify. Only the
# local check host and CEF helpers need this exception. Never ship it.
plain="$stage/helper.plist"
plutil -create xml1 "$plain"
if [[ $id == - ]]; then
    for grants in "$media" "$jit" "$plain"; do
        plutil -insert 'com\.apple\.security\.cs\.disable-library-validation' -bool true "$grants"
    done
fi

sign() {
    codesign --force --options runtime "$timestamp" --sign "$id" "$@"
}
# Sign the libraries before sealing the framework, then sign each process
# with only its own entitlements. Reserve --deep for verification.
for lib in "$cef"/Libraries/*.dylib; do sign "$lib"; done
sign "$cef"
for role in "" " (Alerts)" " (Plugin)" " (GPU)" " (Renderer)"; do
    helper="$fw/Baaz Helper$role.app"
    case $role in
        " (Renderer)"|" (GPU)") sign --entitlements "$jit" "$helper" ;;
        *) sign --entitlements "$plain" "$helper" ;;
    esac
done
sign "$contents/MacOS/mcp-bridge"
sign "$contents/MacOS/baaz-desktop"
sign --entitlements "$media" "$app"
codesign --verify --deep --strict --verbose=2 "$app"

# Also verify code in nonstandard locations such as CEF's Libraries.
find "$app" -type f -print0 > "$stage/files"
while IFS= read -r -d '' binary; do
    kind=$(file -b "$binary")
    [[ $kind == *Mach-O* ]] || continue
    [[ $kind == *arm64* ]] || fail "unexpected architecture in ${binary#"$app/"}"
    codesign --verify --strict "$binary"
    details=$(codesign --display --verbose=4 "$binary" 2>&1)
    [[ $details == *"flags="*"runtime)"* ]] || fail "missing runtime in ${binary#"$app/"}"
    if [[ $id != - ]]; then
        grants=$(codesign --display --entitlements - --xml "$binary" 2>/dev/null)
        [[ $grants != *com.apple.security.cs.disable-library-validation* ]] ||
            fail "local-only library exception in distribution image"
        [[ $details == *"Authority=Developer ID Application:"* && $details == *"Timestamp="* ]] ||
            fail "missing timestamped Developer ID signature in ${binary#"$app/"}"
    fi
    echo "Verified ${binary#"$app/"}"
done < "$stage/files"

name="Baaz-$version-arm64$suffix.dmg"
dmg="$stage/$name"
hdiutil create -quiet -srcfolder "$stage/image" -volname Baaz -format UDZO -fs APFS "$dmg"
hdiutil verify "$dmg"
codesign --force "$timestamp" --sign "$id" "$dmg"
codesign --verify --strict "$dmg"
if ! scripts/check-release-paths.sh "$app"; then
    # Retain only ad hoc test images for local diagnosis. A failed release
    # never reaches submission or the artifact directory.
    if [[ $id == - ]]; then
        rejected=$(mktemp -d "$root/target/check/rejected.XXXXXXXX")
        mv "$dmg" "$rejected/"
        echo "Rejected local rehearsal $rejected/$name" >&2
    fi
    fail "payload path check failed"
fi
if [[ $id != - ]]; then
    xcrun notarytool submit "$dmg" --keychain-profile baaz-notary --wait --output-format json > "$stage/result.json"
    status=$(plutil -extract status raw "$stage/result.json")
    [[ $status == Accepted ]] || fail "notarization $status, see notarytool history --keychain-profile baaz-notary"
    xcrun stapler staple "$dmg"
    xcrun stapler validate "$dmg"
    spctl -a -t open --context context:primary-signature -vv "$dmg"
fi
out=$(mktemp -d "$root/target/check/artifact.XXXXXXXX")
mv "$dmg" "$out/"
echo "Created $out/$name"
