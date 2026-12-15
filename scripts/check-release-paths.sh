#!/bin/bash
# Scan the entire signed payload, including helper executables and dylibs.
# Report only relative filenames and counts so the build log stays shareable.
set -euo pipefail
export LC_ALL=C
scripts=$(cd "$(dirname "$0")" && pwd)
cd "$1"
list=$(mktemp)
trap 'rm -f "$list"' EXIT
find . -type f -print0 > "$list"
seen=0
bad=0
while IFS= read -r -d '' binary; do
    kind=$(file -b "$binary")
    [[ $kind == *Mach-O* ]] || continue
    counts=$(strings -a "$binary" | awk '
        index($0, "/Users/") {n++}
        $0 == "/Users/" {bare++}
        END {print n+0, bare+0}')
    hits=$(python3 "$scripts/count-release-paths.py" "$binary" "$counts")
    [[ $hits =~ ^[0-9]+$ ]] || exit 1
    echo "$binary: $hits home path strings"
    seen=$((seen+1))
    bad=$((bad+hits))
done < "$list"
[[ $seen -gt 0 ]] || { echo "No Mach-O files to check" >&2; exit 1; }
[[ $bad == 0 ]] || { echo "FAILED: $bad home path strings across $seen Mach-O files" >&2; exit 1; }
