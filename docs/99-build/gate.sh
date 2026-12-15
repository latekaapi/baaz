#!/usr/bin/env bash
# Gate runner for the 99 lanes (contract §6). Run from the worktree root:
#   docs/99-build/gate.sh cu pre      docs/99-build/gate.sh mobile post
# Prints one line per command (PASS/FAIL + its last output line) and ends with GATE PASS or GATE FAIL.
# Full logs: $GATE_LOG_DIR (default ~/Projects/c91-wt/<p99cu|p99m>/gates/<timestamp>/).
set -u
lane="${1:?lane: cu|mobile}"; phase="${2:?phase: pre|post}"
case "$lane" in cu) dir=p99cu ;; mobile) dir=p99m ;; *) echo "unknown lane $lane"; exit 2 ;; esac
export AUI_SOURCE_DIR="${AUI_SOURCE_DIR:-$HOME/Projects/agentic-ui}"
logs="${GATE_LOG_DIR:-$HOME/Projects/c91-wt/$dir/gates/$(date +%Y%m%d-%H%M%S)}"; mkdir -p "$logs"
fail=0; n=0
run() {
  n=$((n+1)); local log="$logs/$n.log"
  if bash -c "$1" >"$log" 2>&1; then r=PASS; else r=FAIL; fail=1; fi
  printf '%s  %-70.70s  %s\n' "$r" "$1" "$(grep -v '^\s*$' "$log" | tail -1 | cut -c1-120)"
}
free_gb=$(df -g /System/Volumes/Data | awk 'NR==2{print $4}')
echo "disk free: ${free_gb} GB   logs: $logs"
if [ "$free_gb" -lt 30 ]; then echo "GATE FAIL: under 30 GB free (contract §2)"; exit 1; fi

existing() { for c in "$@"; do [ -d "crates/$c" ] && printf -- '-p %s ' "$c"; done; }

if [ "$phase" = pre ]; then
  if [ "$lane" = cu ]; then
    own=$(existing desktop-core mcp-bridge)
    deps=$(existing transcript-core provider-claude-code provider-codex provider-muse provider-acp)
    [ -n "$own" ] && run "cargo test $own $deps"
    [ -n "$own" ] && run "cargo clippy $own --all-targets -- -D warnings"
    [ -n "$(existing desktop-core)" ] && run "RUSTDOCFLAGS='-D warnings' cargo doc -p desktop-core --no-deps"
    if [ -f crates/desktop-driver/Cargo.toml ]; then
      run "cd crates/desktop-driver && cargo test"
      run "cd crates/desktop-driver && cargo clippy --all-targets -- -D warnings"
      run "cd crates/desktop-driver && cargo test --test licence_ratchet"
    fi
  else
    own=$(existing baaz-remote baaz-remote-sim)
    [ -n "$own" ] && run "cargo test $own"
    [ -n "$own" ] && run "cargo clippy $own --all-targets -- -D warnings"
    [ -n "$(existing baaz-remote)" ] && run "RUSTDOCFLAGS='-D warnings' cargo doc -p baaz-remote --no-deps"
    run "cargo test -p provider --test no_real_cli"
    if [ -f remote/package.json ]; then
      run "cd remote && npm run typecheck"; run "cd remote && npm test"; run "cd remote && npm run lint"
      run "cd remote && npm run build"; run "cd remote && npm run e2e"
    fi
  fi
  run "! cargo tree -d | grep -qE '^(gpui-pre|gpui-kit) v' && echo 'one gpui-pre, one gpui-kit'"
  run "python3 scripts/check-architecture.py"
else
  export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
  run "cargo build --workspace"
  run "cargo test --workspace"
  run "cargo clippy --workspace --all-targets -- -D warnings"
  run "cargo clippy -p baaz --no-default-features -- -D warnings"
  run "RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps"
  run "python3 scripts/check-architecture.py"
  run "python3 scripts/flat-gate.py --no-pixels"
  run "python3 scripts/uiprobe.py --check-docs"
  run "python3 scripts/perf-budgets.py --only store --slack 3"
  if [ "$lane" = cu ] && [ -f crates/desktop-driver/Cargo.toml ]; then
    run "cd crates/desktop-driver && cargo test && cargo test --test licence_ratchet"
  fi
  if [ "$lane" = mobile ] && [ -f remote/package.json ]; then
    run "cd remote && npm run typecheck && npm test && npm run lint && npm run build && npm run e2e"
  fi
  run "cargo build -p baaz"   # last: cargo test leaves a test-support build at the same path
fi
[ "$fail" = 0 ] && echo "GATE PASS ($lane $phase, $n commands)" || echo "GATE FAIL ($lane $phase)"
exit $fail
