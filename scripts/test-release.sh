#!/bin/bash
# Exercise the actual build and verifier. Damage a sealed helper after signing
# succeeds. A build failure before the fault, or reaching DMG creation, fails.
set -euo pipefail
cd "$(dirname "$0")/.."
export TEST_DIR
TEST_DIR=$(mktemp -d)
trap 'rm -rf "$TEST_DIR"' EXIT
cat > "$TEST_DIR/codesign" <<'SH'
#!/bin/bash
set -euo pipefail
app="${!#}"
case "$app" in
    "$PWD"/target/check/release.*/image/Baaz.app) ;;
    *) exec /usr/bin/codesign "$@" ;;
esac
if [[ " $* " == *" --verify "* && -f "$TEST_DIR/planted" ]]; then
    [[ " $* " == *" --deep "* && " $* " == *" --strict "* ]]
    if /usr/bin/codesign "$@"; then exit 0; fi
    touch "$TEST_DIR/checked"
    exit 1
fi
/usr/bin/codesign "$@"
[[ " $* " == *" --sign - "* ]] || exit 0
[[ $(plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist") == sh.baaz.check ]]
helper="$app/Contents/Frameworks/Baaz Helper (Renderer).app"
/usr/bin/codesign --verify --strict "$helper"
plutil -replace CFBundleVersion -string 0.0.999 "$helper/Contents/Info.plist"
if /usr/bin/codesign --verify --strict "$helper" 2>"$TEST_DIR/failure"; then exit 1; fi
touch "$TEST_DIR/planted"
SH
printf '%s\n' '#!/bin/bash' 'touch "$TEST_DIR/packaged"' 'exit 1' > "$TEST_DIR/hdiutil"
chmod +x "$TEST_DIR"/{codesign,hdiutil}
export PATH="$TEST_DIR:$PATH"
code=0
scripts/release.sh --dry-run || code=$?
[[ -e $TEST_DIR/planted ]] || { echo "FAILED to plant the fault" >&2; exit 1; }
cat "$TEST_DIR/failure"
if [[ $code == 0 || ! -e $TEST_DIR/checked || -e $TEST_DIR/packaged ]]; then
    echo "FAILED: packaging did not stop at the invalid nested signature (exit $code)" >&2
    exit 1
fi
echo "Rejected the damaged renderer before packaging (exit $code)"
