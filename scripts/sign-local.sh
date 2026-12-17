#!/bin/bash
# Signs a local build (the check build, a dev bundle) for this Mac:
#
#   scripts/sign-local.sh <path to .app>
#
# With BAAZ_SIGN_IDENTITY set (an Apple Development identity, read with
# `security find-identity -v -p codesigning`; never written into the repo),
# the app and everything inside it are signed with that identity. The
# app's designated requirement then names its bundle id and the Team ID
# rather than this build's code hash, so macOS keeps the app's Accessibility and Screen Recording grants
# across rebuilds. A failure stops the build: a half-signed app would ask
# for its grants again without saying why.
#
# Without it, the app is signed ad hoc, as before: it launches here, and
# each rebuild is a new app to macOS's privacy settings.
#
# Either way every process is signed with the hardened runtime (as the
# release is), so a launch with `--env DYLD_INSERT_LIBRARIES=…` or any other
# DYLD_* variable cannot load code into a build that holds the person's
# grants. Each process gets only its own entitlements: the renderer and GPU
# helpers JIT, the app may use the camera and microphone for a page. With an
# identity, library validation stays on in every process: the bundled CEF is
# signed with the same team, so only it loads. An ad hoc build must turn
# library validation off (ad hoc code has no team for CEF to match; macOS
# refuses it with "different Team IDs"), so it ships without the desktop
# driver: computer use needs an identity. The script ends by checking that
# every Mach-O inside carries the runtime flag.
set -euo pipefail
app="${1:?usage: sign-local.sh <path to .app>}"
contents="$app/Contents"
fw="$contents/Frameworks"
cef="$fw/Chromium Embedded Framework.framework"
grants="$(mktemp -d "${TMPDIR:-/tmp}/baaz-sign.XXXXXX")"
trap 'rm -rf "$grants"' EXIT
media="$grants/media.plist"
jit="$grants/jit.plist"
plain="$grants/plain.plist"
for plist in "$media" "$jit" "$plain"; do plutil -create xml1 "$plist"; done
plutil -insert com\\.apple\\.security\\.device\\.camera -bool true "$media"
plutil -insert com\\.apple\\.security\\.device\\.audio-input -bool true "$media"
plutil -insert com\\.apple\\.security\\.cs\\.allow-jit -bool true "$jit"
bundle_id="$(plutil -extract CFBundleIdentifier raw "$contents/Info.plist")"
requirement=()
if [ -n "${BAAZ_SIGN_IDENTITY:-}" ]; then
    identity="$BAAZ_SIGN_IDENTITY"
    # The Team ID is the certificate's OU, read here and written nowhere.
    team="$(security find-certificate -c "$BAAZ_SIGN_IDENTITY" -p \
        | openssl x509 -noout -subject -nameopt multiline \
        | awk -F' = ' '/organizationalUnitName/ { print $2; exit }')"
    [ -n "$team" ] || { echo "sign-local: no Team ID in the signing certificate" >&2; exit 1; }
    # The app's requirement names its bundle id and the team, not a code hash.
    requirement=(-r="designated => identifier \"$bundle_id\" and anchor apple generic and certificate leaf[subject.OU] = \"$team\" and certificate 1[field.1.2.840.113635.100.6.2.1] exists")
else
    identity=-
    # Ad hoc code has no team for the bundled CEF to match, so library
    # validation stays off here and a swapped framework would load into the
    # app; an app like that must not hold the person's computer-use grants,
    # so it does not carry the desktop driver.
    for plist in "$media" "$jit" "$plain"; do
        plutil -insert 'com\.apple\.security\.cs\.disable-library-validation' -bool true "$plist"
    done
    if [ -e "$contents/MacOS/baaz-desktop" ]; then
        rm -f "$contents/MacOS/baaz-desktop"
        echo "sign-local: ad hoc build, so no desktop driver (set BAAZ_SIGN_IDENTITY to sign with your identity and keep it)" >&2
    fi
fi
sign() {
    codesign --force --options runtime --sign "$identity" "$@"
}
# Inside out: libraries, the framework, each helper with its own
# entitlements, the side binaries, then the app.
if [ -d "$cef" ]; then
    for lib in "$cef"/Libraries/*.dylib; do [ -e "$lib" ] && sign "$lib"; done
    sign "$cef"
fi
for helper in "$fw"/*.app; do
    [ -d "$helper" ] || continue
    case "$helper" in
        *" (Renderer).app"|*" (GPU).app") sign --entitlements "$jit" "$helper" ;;
        *) sign --entitlements "$plain" "$helper" ;;
    esac
done
main="$(plutil -extract CFBundleExecutable raw "$contents/Info.plist")"
for binary in "$contents"/MacOS/*; do
    [ -f "$binary" ] && [ "${binary##*/}" != "$main" ] && sign "$binary"
done
sign --entitlements "$media" ${requirement[@]+"${requirement[@]}"} "$app"
codesign --verify --deep --strict "$app"
find "$app" -type f -print0 | while IFS= read -r -d '' binary; do
    kind="$(file -b "$binary")"
    [[ $kind == *Mach-O* ]] || continue
    details="$(codesign --display --verbose=1 "$binary" 2>&1)"
    [[ $details == *"flags="*"runtime)"* ]] \
        || { echo "sign-local: no hardened runtime on ${binary#"$app/"}" >&2; exit 1; }
done
