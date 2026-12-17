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
set -euo pipefail
app="${1:?usage: sign-local.sh <path to .app>}"
if [ -n "${BAAZ_SIGN_IDENTITY:-}" ]; then
    # The Team ID is the certificate's OU, read here and written nowhere.
    team="$(security find-certificate -c "$BAAZ_SIGN_IDENTITY" -p \
        | openssl x509 -noout -subject -nameopt multiline \
        | awk -F' = ' '/organizationalUnitName/ { print $2; exit }')"
    [ -n "$team" ] || { echo "sign-local: no Team ID in the signing certificate" >&2; exit 1; }
    bundle_id="$(plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist")"
    # What is inside first, each with its own requirement; then the app,
    # whose requirement names its bundle id and the team, not a code hash.
    codesign --force --deep --sign "$BAAZ_SIGN_IDENTITY" "$app"
    codesign --force --sign "$BAAZ_SIGN_IDENTITY" \
        -r="designated => identifier \"$bundle_id\" and anchor apple generic and certificate leaf[subject.OU] = \"$team\" and certificate 1[field.1.2.840.113635.100.6.2.1] exists" \
        "$app"
else
    codesign --force --deep --sign - "$app" >/dev/null 2>&1 || true
fi
