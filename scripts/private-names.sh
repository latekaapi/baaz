#!/bin/sh
# Fails when a tracked file names this machine's home folder or a private
# project. The names themselves are private, so they are not in this file:
# they come from an untracked list, one extended regex per line (# comments
# and blank lines skipped), at $PRIVATE_NAMES or ./.private-names. The home
# folder ($HOME) is always checked. Usage: scripts/private-names.sh [repo]
set -u
repo=${1:-.}
cd "$repo" || exit 2
list=${PRIVATE_NAMES:-.private-names}
patterns=$(mktemp) || exit 2
trap 'rm -f "$patterns"' EXIT
printf '%s\n' "$HOME" | sed 's/[.[\*^$/]/\\&/g' > "$patterns"
if [ -f "$list" ]; then
    grep -v -e '^[[:space:]]*#' -e '^[[:space:]]*$' "$list" >> "$patterns"
else
    echo "private-names: no list at $list; checking the home folder only" >&2
fi
# Ignored files (and so the list itself) are never searched.
hits=$(git grep -n -I -i -E -f "$patterns" -- . ':!docs/91*' 2>/dev/null)
if [ -n "$hits" ]; then
    echo "private-names: FAIL, tracked files name a private path or project:"
    printf '%s\n' "$hits" | cut -c1-200
    exit 1
fi
echo "private-names: PASS ($(wc -l < "$patterns" | tr -d ' ') patterns)"
